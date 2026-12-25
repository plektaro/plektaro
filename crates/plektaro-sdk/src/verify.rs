// SPDX-License-Identifier: MIT
//! The verifier (RFC 0001, 12): replays a log in the order of its clock and checks it against its rules – every
//! record signed by a key valid at that point, chains without forks, every event allowed by the rules in force when it
//! was written. Then it answers for refs (`plk verify ref`) and deployments (`plk verify deploy`).
//!
//! What needs the Git objects – whether a move is a fast-forward, a linear history, which files a proposal changes – is
//! not checked here yet (OPEN) and is listed in [`Verifier::unchecked`].

use std::collections::{BTreeMap, BTreeSet};

use kernoid_base::Sha256Hash;
use kernoid_base::log::{ChainProblem, DeviceId, EventHash, checkpoint::Checkpoint};
use kernoid_crypt::pq::HybridVerifyingKey;

use crate::{
    events::{self, Payload, Revocation, Run, Verdict, valid_git_id, valid_handle},
    log::{PLEKTARO, WorkLog, verifying_key},
    rules::{Approvals, Environment, RuleSet, glob},
    time::{duration_ms, rfc3339_ms},
};

/// The handle of the work's own devices: a server, a runner.
pub const WORK: &str = "work";

/// Something wrong in a log, with the event it is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// The event, if one.
    pub event: Option<EventHash>,
    /// What is wrong, in English.
    pub text: String,
}

/// The answer of a check, as `plk verify` exits with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// It holds. Exit code 0.
    Valid,
    /// It does not. Exit code 1.
    Invalid,
    /// It cannot be told: events are missing. Exit code 2.
    Undecidable,
}

impl Outcome {
    /// The exit code of `plk verify`.
    pub fn exit_code(self) -> i32 {
        match self {
            Outcome::Valid => 0,
            Outcome::Invalid => 1,
            Outcome::Undecidable => 2,
        }
    }
}

/// An answer with its reasons.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    /// Whether it holds.
    pub outcome: Outcome,
    /// Why, in English.
    pub reasons: Vec<String>,
}

impl Answer {
    fn new(outcome: Outcome, reasons: Vec<String>) -> Self {
        Answer { outcome, reasons }
    }
}

#[derive(Debug, Clone)]
struct Key {
    handle: String,
    device: String,
    key: HybridVerifyingKey,
    /// The kind of revocation, when the revocation was written, and from when the key's events do not count.
    revoked: Option<(Revocation, u64, Option<u64>)>,
}

#[derive(Debug, Clone)]
struct Person {
    left: bool,
    keys: usize,
}

#[derive(Debug, Clone)]
struct Pending {
    version: u32,
    prev: EventHash,
    set: RuleSet,
    approvals: BTreeSet<String>,
}

/// A proposal as the log has it now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proposal {
    /// Who signed it: a person's handle.
    pub author: String,
    /// The ref it asks to bring its commits into.
    pub into: String,
    /// The commit it stands at, `git:…` – the last `proposal_head`'s.
    pub head: String,
}

/// A key the work knows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownKey {
    /// Its id, `sha256:…`.
    pub key: Sha256Hash,
    /// Whose: a person's handle, or `work`.
    pub handle: String,
    /// The device's name, to show.
    pub device: String,
    /// Whether it was revoked.
    pub revoked: bool,
}

#[derive(Debug, Clone)]
struct Review {
    handle: String,
    key: Sha256Hash,
    proposal: Option<EventHash>,
    head: String,
    verdict: Verdict,
    withdrawn: bool,
    /// Its place in the replay: a later verdict of a person replaces an earlier one.
    order: usize,
}

/// A move of a ref and whether the rules in force allowed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefMove {
    /// The `ref_update` event.
    pub event: EventHash,
    /// The ref.
    pub reference: String,
    /// Where it stood.
    pub from: Option<String>,
    /// Where it stands.
    pub to: Option<String>,
    /// Who moved it.
    pub by: String,
    /// Where the proposal it says it merges stood then, `git:…`, if the ref was protected. That it brings this and
    /// nothing else takes the Git objects to tell.
    pub merges: Option<String>,
    /// `Ok` if the rules allowed it, or why not.
    pub allowed: Result<(), String>,
}

/// A deployment someone asked for (RFC 0001, 7.6), as the log has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deployment {
    /// The `deployment_request` event – what approvals name.
    pub request: EventHash,
    /// The environment's name.
    pub environment: String,
    /// The commit, `git:…`.
    pub commit: String,
    /// The CI run that asked, if one did.
    pub run: Option<Run>,
    /// Who asked: a person's handle, or `work` for a run that names no one.
    pub requester: String,
    /// When, by the signer's clock.
    pub wall_ms: u64,
    /// The approvals that name it, in the log's order – whether they count is [`Verifier::deploy`]'s to say.
    pub approvals: Vec<GivenApproval>,
    /// What came of it, once a device of the work reported it: the last report.
    pub result: Option<events::Outcome>,
}

/// An approval of a deployment, as the log has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GivenApproval {
    /// The `approval` event.
    pub event: EventHash,
    /// Who signed it.
    pub handle: String,
    /// When, by the signer's clock.
    pub wall_ms: u64,
    /// Until when it holds, RFC 3339, if it says.
    pub expires: Option<String>,
    /// Whether it was withdrawn.
    pub withdrawn: bool,
}

#[derive(Debug, Clone)]
struct Request {
    environment: String,
    commit: String,
    requester: String,
    run: Option<Run>,
    wall_ms: u64,
    order: usize,
    result: Option<events::Outcome>,
}

#[derive(Debug, Clone)]
struct Approval {
    request: EventHash,
    handle: String,
    key: Sha256Hash,
    wall_ms: u64,
    order: usize,
    expires: Option<String>,
    withdrawn: bool,
}

/// A log replayed against its rules.
#[derive(Debug)]
pub struct Verifier {
    work: Option<(EventHash, String)>,
    rules: Option<(EventHash, u32, RuleSet)>,
    persons: BTreeMap<String, Person>,
    keys: BTreeMap<Sha256Hash, Key>,
    pending: BTreeMap<EventHash, Pending>,
    proposals: BTreeMap<EventHash, Proposal>,
    reviews: BTreeMap<EventHash, Review>,
    moves: Vec<RefMove>,
    requests: BTreeMap<EventHash, Request>,
    approvals: BTreeMap<EventHash, Approval>,
    /// How each check of a commit ended last, by commit and name.
    checks: BTreeMap<(String, String), events::Outcome>,
    /// Every event that counts.
    counted: BTreeSet<EventHash>,
    /// Every event in the log.
    present: BTreeSet<EventHash>,
    problems: Vec<Problem>,
    missing: Vec<String>,
    /// Events before the genesis: wrong if the genesis is there, otherwise the copy is not complete.
    early: Vec<EventHash>,
    /// The heads of the log, signed by keys valid when they were written.
    heads: Vec<SignedHead>,
}

/// A head of the log (KPR 0013, 3): what a device – a server, with every push – had of it.
#[derive(Debug, Clone)]
pub struct SignedHead {
    /// The `kernoid_head` event.
    pub event: EventHash,
    /// Whose device signed it: a person's handle, or `work`.
    pub by: String,
    /// When, by the signer's clock: milliseconds since 1970-01-01 UTC.
    pub wall_ms: u64,
    /// What it names.
    pub checkpoint: Checkpoint,
}

impl SignedHead {
    /// What `log` lacks of what this head names: an empty list if it holds all of it.
    pub fn lacking(&self, log: &WorkLog) -> Vec<String> {
        self.checkpoint
            .behind(log.events())
            .into_iter()
            .map(|behind| {
                let held = behind.held.map_or("none".to_owned(), |held| format!("up to {}", held.seq));
                format!(
                    "a head of {} ({}) names device {} up to event {}; this copy holds {held}",
                    self.by, self.event, behind.device, behind.named.seq
                )
            })
            .collect()
    }
}

impl Verifier {
    /// Replays a log.
    pub fn new(log: &WorkLog) -> Self {
        let mut verifier = Verifier {
            work: None,
            rules: None,
            persons: BTreeMap::new(),
            keys: BTreeMap::new(),
            pending: BTreeMap::new(),
            proposals: BTreeMap::new(),
            reviews: BTreeMap::new(),
            moves: Vec::new(),
            requests: BTreeMap::new(),
            approvals: BTreeMap::new(),
            checks: BTreeMap::new(),
            counted: BTreeSet::new(),
            present: log.records().map(|(id, _)| *id).collect(),
            problems: Vec::new(),
            missing: Vec::new(),
            early: Vec::new(),
            heads: Vec::new(),
        };
        let mut forked: BTreeMap<DeviceId, u64> = BTreeMap::new();
        for problem in log.events().verify() {
            match problem {
                ChainProblem::Fork { device, seq } => {
                    verifier.problem(None, format!("device {device} is forked at position {seq}"));
                    let at = forked.entry(device).or_insert(seq);
                    *at = (*at).min(seq);
                }
                ChainProblem::Gap { device, from, to } => {
                    verifier.missing.push(format!("events {from} to {to} of device {device} are missing"));
                }
                ChainProblem::BrokenLink { device, event } => {
                    verifier.problem(Some(event), format!("does not follow the previous event of device {device}"));
                }
            }
        }
        for (id, event) in log.events().ordered() {
            if forked.get(event.device()).is_some_and(|seq| event.seq >= *seq) {
                continue;
            }
            let record = log.get(&id).expect("every event of a work log has its record");
            verifier.replay(id, record, event.time.wall_ms);
        }
        match verifier.work.is_none() {
            true => verifier.missing.push(match log.is_empty() {
                true => "the log is empty".into(),
                false => "the genesis event (`work`) is missing".into(),
            }),
            false => {
                for id in std::mem::take(&mut verifier.early) {
                    verifier.problem(Some(id), "written before the genesis");
                }
            }
        }
        // A copy that lacks what one of its own heads names is not complete: something was left out.
        let lacking: Vec<String> = verifier.heads.iter().flat_map(|head| head.lacking(log)).collect();
        verifier.missing.extend(lacking);
        verifier
    }

    fn problem(&mut self, event: Option<EventHash>, text: impl Into<String>) {
        self.problems.push(Problem { event, text: text.into() });
    }

    fn replay(&mut self, id: EventHash, record: &kernoid_crypt::signed::Signed, wall_ms: u64) {
        let event = record.event();
        let payload: Payload = match event.payload() {
            Ok(payload) => payload,
            Err(error) if KINDS.contains(&event.kind.as_str()) => {
                return self.problem(Some(id), format!("a malformed {}: {error}", event.kind));
            }
            // A kind of a later version: kept, not read.
            Err(_) => return,
        };

        // The genesis brings the first keys: its signer must be one of them.
        if self.work.is_none() {
            let Payload::Work { name, founders, rules } = payload else {
                return self.early.push(id);
            };
            let mut keys = BTreeMap::new();
            for founder in &founders {
                let Some(key) = verifying_key(&founder.public) else {
                    return self.problem(Some(id), format!("the key of founder {} is not valid", founder.handle));
                };
                if !valid_handle(&founder.handle) || founder.handle == WORK {
                    return self.problem(Some(id), format!("not a valid handle: {:?}", founder.handle));
                }
                let device = founder.device.clone();
                keys.insert(key.id(), Key { handle: founder.handle.clone(), device, key, revoked: None });
            }
            let Some(signer) = keys.get(record.key()) else {
                return self.problem(Some(id), "the genesis is not signed by a founder");
            };
            if record.verify(PLEKTARO, &signer.key).is_err() {
                return self.problem(Some(id), "the signature of the genesis is not valid");
            }
            for key in keys.values() {
                let person = self.persons.entry(key.handle.clone()).or_insert(Person { left: false, keys: 0 });
                person.keys += 1;
            }
            self.keys = keys;
            self.work = Some((id, name));
            self.rules = Some((id, 1, rules));
            self.counted.insert(id);
            return;
        }

        let Some(key) = self.keys.get(record.key()).cloned() else {
            return self.problem(Some(id), "signed by a key the work does not know");
        };
        if record.verify(PLEKTARO, &key.key).is_err() {
            return self.problem(Some(id), "the signature is not valid");
        }
        if let Some((reason, at, from)) = key.revoked {
            let after = match reason {
                Revocation::Compromised => wall_ms >= from.unwrap_or(at),
                Revocation::Lost | Revocation::Retired => wall_ms > at,
            };
            if after {
                return self.problem(Some(id), "signed by a revoked key");
            }
        }
        let signer = key.handle.clone();
        if signer != WORK && self.persons.get(&signer).is_none_or(|p| p.left) {
            return self.problem(Some(id), format!("{signer} is no person of the work"));
        }
        let rules = self.rules.as_ref().expect("set by the genesis").2.clone();
        let is_member = |handle: &str| rules.in_group(&rules.members.group, handle);

        match payload {
            Payload::Work { .. } => return self.problem(Some(id), "a second genesis"),
            Payload::Person { handle, .. } => {
                if !is_member(&signer) {
                    return self.problem(Some(id), format!("{signer} may not add persons"));
                }
                if !valid_handle(&handle) || handle == WORK || self.persons.contains_key(&handle) {
                    return self.problem(Some(id), format!("{handle:?} cannot join"));
                }
                self.persons.insert(handle, Person { left: false, keys: 0 });
            }
            Payload::KeyAdded { handle, public, device } => {
                let Some(new) = verifying_key(&public) else {
                    return self.problem(Some(id), "not a valid key");
                };
                let first = handle == WORK || self.persons.get(&handle).is_some_and(|p| p.keys == 0);
                let allowed = match first {
                    true => is_member(&signer),
                    false => signer == handle,
                };
                if !allowed || (handle != WORK && self.persons.get(&handle).is_none_or(|p| p.left)) {
                    return self.problem(Some(id), format!("{signer} may not add a key of {handle}"));
                }
                if self.keys.contains_key(&new.id()) {
                    return self.problem(Some(id), "the key is known already");
                }
                if let Some(person) = self.persons.get_mut(&handle) {
                    person.keys += 1;
                }
                self.keys.insert(new.id(), Key { handle, device, key: new, revoked: None });
            }
            Payload::KeyRevoked { key: revoked, reason, from } => {
                let Some(target) = revoked.parse::<Sha256Hash>().ok().filter(|k| self.keys.contains_key(k)) else {
                    return self.problem(Some(id), "revokes a key the work does not know");
                };
                let owner = self.keys[&target].handle.clone();
                if signer != owner && !is_member(&signer) {
                    return self.problem(Some(id), format!("{signer} may not revoke a key of {owner}"));
                }
                let from = match from.as_deref().map(rfc3339_ms) {
                    Some(None) => return self.problem(Some(id), "from: not RFC 3339 in UTC"),
                    Some(Some(ms)) => Some(ms),
                    None => None,
                };
                let key = self.keys.get_mut(&target).expect("checked above");
                key.revoked.get_or_insert((reason, wall_ms, from));
            }
            Payload::KeyLink { .. } => {}
            Payload::PersonLeft { handle } => {
                if signer != handle && !is_member(&signer) {
                    return self.problem(Some(id), format!("{signer} may not let {handle} leave"));
                }
                match self.persons.get_mut(&handle) {
                    Some(person) => person.left = true,
                    None => return self.problem(Some(id), format!("{handle} is no person of the work")),
                }
            }
            Payload::Rules { version, replaces, set } => {
                let (in_force, in_force_version, _) = self.rules.as_ref().expect("set by the genesis");
                let Ok(prev) = replaces.parse::<EventHash>() else {
                    return self.problem(Some(id), "replaces: not an event id");
                };
                if prev != *in_force || version != in_force_version + 1 {
                    return self.problem(Some(id), "does not replace the rule set in force");
                }
                self.pending.insert(id, Pending { version, prev, set, approvals: BTreeSet::new() });
            }
            Payload::RulesApproval { rules: proposed } => {
                let Some(pending) = proposed.parse().ok().and_then(|p: EventHash| self.pending.get_mut(&p)) else {
                    return self.problem(Some(id), "approves no rule set that waits");
                };
                if !rules.in_group(&rules.rules.group, &signer) {
                    return self.problem(Some(id), format!("{signer} may not approve rule sets"));
                }
                pending.approvals.insert(signer.clone());
                if pending.approvals.len() as u32 >= rules.rules.threshold {
                    let proposed: EventHash = proposed.parse().expect("parsed above");
                    let pending = self.pending.remove(&proposed).expect("found above");
                    let losing: Vec<EventHash> =
                        self.pending.iter().filter(|(_, p)| p.prev == pending.prev).map(|(id, _)| *id).collect();
                    for other in losing {
                        self.pending.remove(&other);
                        self.problem(Some(other), format!("a competing rule set lost to {proposed}"));
                    }
                    self.rules = Some((proposed, pending.version, pending.set));
                }
            }
            Payload::RefUpdate { reference, from, to, by, proposal } => {
                let actor = match (signer.as_str(), by) {
                    (WORK, Some(by)) => by,
                    (WORK, None) => WORK.to_owned(),
                    (_, _) => signer.clone(),
                };
                if [&from, &to].into_iter().flatten().any(|id| !valid_git_id(id)) {
                    return self.problem(Some(id), "from or to is not a Git object id in SHA-256");
                }
                let proposal = match proposal.map(|p| p.parse::<EventHash>()) {
                    Some(Ok(p)) => Some(p),
                    Some(Err(_)) => return self.problem(Some(id), "proposal: not an event id"),
                    None => None,
                };
                let allowed = self.allowed_move(&rules, &reference, to.as_deref(), &actor, proposal.as_ref(), None);
                if let Some(other) = self
                    .moves
                    .iter()
                    .find(|m| m.allowed.is_ok() && m.reference == reference && m.from == from && m.to != to)
                {
                    let other = other.event;
                    self.problem(Some(id), format!("{reference} diverges: {other} moved it from the same place"));
                }
                if let Err(why) = &allowed {
                    self.problem(Some(id), format!("{reference}: {why}"));
                }
                let merges = proposal.filter(|_| rules.protection(&reference).is_some());
                let merges = merges.and_then(|p| self.proposals.get(&p)).map(|p| p.head.clone());
                self.moves.push(RefMove { event: id, reference, from, to, by: actor, merges, allowed });
            }
            Payload::Proposal { into, head, .. } => {
                if !valid_git_id(&head) {
                    return self.problem(Some(id), "head is not a Git object id in SHA-256");
                }
                self.proposals.insert(id, Proposal { author: signer, into, head });
            }
            Payload::ProposalHead { proposal, head } => {
                let Some(found) = proposal.parse().ok().and_then(|p: EventHash| self.proposals.get_mut(&p)) else {
                    return self.problem(Some(id), "moves no proposal the log knows");
                };
                if found.author != signer && signer != WORK {
                    return self.problem(Some(id), format!("{signer} may not move this proposal"));
                }
                if !valid_git_id(&head) {
                    return self.problem(Some(id), "head is not a Git object id in SHA-256");
                }
                found.head = head;
            }
            Payload::Review { proposal, head, verdict, .. } => {
                let proposal = match proposal.map(|p| p.parse::<EventHash>()) {
                    Some(Ok(p)) if self.proposals.contains_key(&p) => Some(p),
                    Some(_) => return self.problem(Some(id), "reviews no proposal the log knows"),
                    None => None,
                };
                if !valid_git_id(&head) {
                    return self.problem(Some(id), "head is not a Git object id in SHA-256");
                }
                let (key, order) = (*record.key(), self.counted.len());
                let review = Review { handle: signer, key, proposal, head, verdict, withdrawn: false, order };
                self.reviews.insert(id, review);
            }
            Payload::ReviewWithdrawn { review } => {
                match review.parse().ok().and_then(|r: EventHash| self.reviews.get_mut(&r)) {
                    Some(found) if found.handle == signer => found.withdrawn = true,
                    _ => return self.problem(Some(id), "withdraws no review of the signer"),
                }
            }
            Payload::ProposalClosed { proposal, .. } => {
                if !proposal.parse().is_ok_and(|p: EventHash| self.proposals.contains_key(&p)) {
                    return self.problem(Some(id), "closes no proposal the log knows");
                }
            }
            Payload::DeploymentRequest { environment, commit, by, run } => {
                if !valid_git_id(&commit) {
                    return self.problem(Some(id), "commit is not a Git object id in SHA-256");
                }
                let requester = match (signer.as_str(), by) {
                    (WORK, Some(by)) => by,
                    _ => signer,
                };
                let order = self.counted.len();
                let request = Request { environment, commit, requester, run, wall_ms, order, result: None };
                self.requests.insert(id, request);
            }
            Payload::Approval { request, expires } => {
                let Ok(request) = request.parse::<EventHash>() else {
                    return self.problem(Some(id), "request: not an event id");
                };
                let (key, order) = (*record.key(), self.counted.len());
                let approval = Approval { request, handle: signer, key, wall_ms, order, expires, withdrawn: false };
                self.approvals.insert(id, approval);
            }
            Payload::ApprovalWithdrawn { approval } => {
                match approval.parse().ok().and_then(|a: EventHash| self.approvals.get_mut(&a)) {
                    Some(found) if found.handle == signer => found.withdrawn = true,
                    _ => return self.problem(Some(id), "withdraws no approval of the signer"),
                }
            }
            Payload::Deployed { request, result } => {
                if signer != WORK {
                    return self.problem(Some(id), "a deployment is reported by a device of the work only");
                }
                match request.parse().ok().and_then(|r: EventHash| self.requests.get_mut(&r)) {
                    Some(found) => found.result = Some(result),
                    None => return self.problem(Some(id), "reports no deployment the log knows"),
                }
            }
            Payload::Check { commit, name, result, .. } => {
                if signer != WORK {
                    return self.problem(Some(id), "a check is reported by a device of the work only");
                }
                if !valid_git_id(&commit) {
                    return self.problem(Some(id), "commit is not a Git object id in SHA-256");
                }
                self.checks.insert((commit, name), result);
            }
            Payload::Head { .. } => match Checkpoint::from_event(record.event()) {
                Ok(checkpoint) => self.heads.push(SignedHead { event: id, by: signer.clone(), wall_ms, checkpoint }),
                Err(error) => return self.problem(Some(id), format!("a malformed kernoid_head: {error}")),
            },
        }
        self.counted.insert(id);
    }

    /// Whether the rules allow `actor` to move `reference` to `to` – directly, or by merging `proposal`, which stands
    /// at `head` if given, otherwise where the log says.
    fn allowed_move(
        &self,
        rules: &RuleSet,
        reference: &str,
        to: Option<&str>,
        actor: &str,
        proposal: Option<&EventHash>,
        head: Option<&str>,
    ) -> Result<(), String> {
        if actor != WORK && self.persons.get(actor).is_none_or(|p| p.left) {
            return Err(format!("{actor} is no person of the work"));
        }
        let Some(protect) = rules.protection(reference) else {
            return Ok(());
        };
        let Some(to) = to else {
            return match protect.delete {
                true => Ok(()),
                false => Err("may not be deleted".into()),
            };
        };
        // Whoever moves it: what is brought has passed the checks.
        let brought = match proposal {
            Some(id) => head.or_else(|| self.proposals.get(id).map(|p| p.head.as_str())).unwrap_or(to),
            None => to,
        };
        let mut why = self.lacking_checks(&protect.checks, brought);
        let passed = why.is_empty();
        if let Some(push) = &protect.push {
            if rules.in_group(&push.group, actor) {
                let mut persons: BTreeSet<&str> = self.approving(None, to, &push.group, rules).collect();
                persons.insert(actor);
                match persons.len() as u32 >= push.threshold {
                    true if passed => return Ok(()),
                    true => return Err(why.join("; ")),
                    false => why.push(format!("{} of {} persons of {}", persons.len(), push.threshold, push.group)),
                }
            } else {
                why.push(format!("{actor} is not in {}", push.group));
            }
        }
        match (proposal, &protect.reviews) {
            (Some(id), reviews) => {
                let Some(proposal) = self.proposals.get(id) else {
                    return Err("merges a proposal the log does not know".into());
                };
                if proposal.into != reference {
                    return Err(format!("merges a proposal into {}", proposal.into));
                }
                let Some(reviews) = reviews else {
                    why.push("no rule allows merges".into());
                    return Err(why.join("; "));
                };
                let standing = self.standing(id, head.unwrap_or(&proposal.head));
                let blocked = standing
                    .iter()
                    .any(|(handle, verdict)| *verdict == Verdict::Changes && rules.in_group(&reviews.group, handle));
                let approvals = standing
                    .iter()
                    .filter(|(handle, verdict)| {
                        **verdict == Verdict::Approve
                            && rules.in_group(&reviews.group, handle)
                            && (reviews.author_counts || **handle != proposal.author)
                    })
                    .count() as u32;
                match (blocked, approvals >= reviews.threshold) {
                    (false, true) if passed => return Ok(()),
                    (false, true) => {}
                    (true, _) => why.push(format!("a person of {} asks for changes", reviews.group)),
                    (false, false) => why.push(format!("{approvals} of {} reviews", reviews.threshold)),
                }
            }
            (None, _) if protect.push.is_none() => why.push("only merges of proposals move it".into()),
            (None, _) => {}
        }
        Err(why.join("; "))
    }

    /// Why the checks `names` do not hold on `commit`, each that does not.
    fn lacking_checks(&self, names: &[String], commit: &str) -> Vec<String> {
        let ended = |name: &String| self.checks.get(&(commit.to_owned(), name.clone()));
        let why = |name: &String| match ended(name) {
            Some(events::Outcome::Done) => None,
            Some(events::Outcome::Failed) => Some(format!("the check {name} failed on {commit}")),
            None => Some(format!("the check {name} has no result on {commit}")),
        };
        names.iter().filter_map(why).collect()
    }

    /// The checks `reference` asks for, and how each ended last on `commit`, if it did.
    pub fn checks(&self, reference: &str, commit: &str) -> Vec<(String, Option<events::Outcome>)> {
        let protect = self.rules().and_then(|(_, rules)| rules.protection(reference));
        let ended = |name: &String| self.checks.get(&(commit.to_owned(), name.clone())).copied();
        protect.into_iter().flat_map(|p| &p.checks).map(|name| (name.clone(), ended(name))).collect()
    }

    /// Whether the rules in force would let `actor` merge the commit `head` into `reference` now – as `proposal`, or
    /// directly. Why not, if not. As far as the log tells: the shape of the history is not checked.
    pub fn may_merge(
        &self,
        reference: &str,
        head: &str,
        actor: &str,
        proposal: Option<&EventHash>,
    ) -> Result<(), String> {
        let Some((_, rules)) = self.rules() else { return Ok(()) };
        // Without a proposal, the merge's commit counts, which there is not yet: nothing was said of it.
        let to = if proposal.is_some() { head } else { "the merge's own commit (sign a proposal: its head counts)" };
        self.allowed_move(rules, reference, Some(to), actor, proposal, Some(head))
    }

    /// The persons of `group` with a standing approving review of exactly `head` – of `proposal`, or of any.
    fn approving<'a>(
        &'a self,
        proposal: Option<&'a EventHash>,
        head: &'a str,
        group: &'a str,
        rules: &'a RuleSet,
    ) -> impl Iterator<Item = &'a str> + 'a {
        self.reviews
            .values()
            .filter(move |r| {
                !r.withdrawn
                    && r.verdict == Verdict::Approve
                    && r.head == head
                    && proposal.is_none_or(|p| r.proposal.as_ref() == Some(p))
                    && rules.in_group(group, &r.handle)
                    && !self.compromised(&r.key)
            })
            .map(|r| r.handle.as_str())
    }

    /// Each person's latest standing verdict on `head` of a proposal.
    fn standing(&self, proposal: &EventHash, head: &str) -> BTreeMap<&str, Verdict> {
        let mut reviews: Vec<&Review> = self
            .reviews
            .values()
            .filter(|r| r.proposal.as_ref() == Some(proposal) && r.head == head && !r.withdrawn)
            .filter(|r| !self.compromised(&r.key))
            .collect();
        reviews.sort_by_key(|r| r.order);
        reviews.into_iter().map(|r| (r.handle.as_str(), r.verdict)).collect()
    }

    fn compromised(&self, key: &Sha256Hash) -> bool {
        self.keys.get(key).is_some_and(|k| matches!(k.revoked, Some((Revocation::Compromised, ..))))
    }

    /// The work's id and name, once the genesis is there.
    pub fn work(&self) -> Option<(&EventHash, &str)> {
        self.work.as_ref().map(|(id, name)| (id, name.as_str()))
    }

    /// The rule set in force and its event.
    pub fn rules(&self) -> Option<(&EventHash, &RuleSet)> {
        self.rules.as_ref().map(|(id, _, set)| (id, set))
    }

    /// What is wrong in the log.
    pub fn problems(&self) -> &[Problem] {
        &self.problems
    }

    /// Every move of a ref, in the order of the log.
    pub fn moves(&self) -> &[RefMove] {
        &self.moves
    }

    /// The keys the work knows, revoked ones included.
    pub fn keys(&self) -> Vec<KnownKey> {
        let view = |(id, k): (&Sha256Hash, &Key)| KnownKey {
            key: *id,
            handle: k.handle.clone(),
            device: k.device.clone(),
            revoked: k.revoked.is_some(),
        };
        self.keys.iter().map(view).collect()
    }

    /// Whose key `key` is, if the work knows it.
    pub fn holder(&self, key: &Sha256Hash) -> Option<&str> {
        self.keys.get(key).map(|k| k.handle.as_str())
    }

    /// A proposal of the log.
    pub fn proposal(&self, id: &EventHash) -> Option<&Proposal> {
        self.proposals.get(id)
    }

    /// The heads of the log, in the log's order.
    pub fn heads(&self) -> &[SignedHead] {
        &self.heads
    }

    /// What the verifier did not check, because it needs the Git objects.
    pub fn unchecked(&self) -> &'static [&'static str] {
        &[
            "whether moves of protected refs are fast-forwards (force)",
            "whether new commits of a linear history have one parent (history)",
            "which files a proposal changes (paths)",
            MERGES,
        ]
    }

    /// `plk verify log`: every record well formed, signed by a key valid at that point and allowed by the rules.
    pub fn log(&self) -> Answer {
        let mut reasons: Vec<String> = self.problems.iter().map(describe).collect();
        let outcome = match (self.problems.is_empty(), self.missing.is_empty()) {
            (false, _) => Outcome::Invalid,
            (true, false) => Outcome::Undecidable,
            (true, true) => Outcome::Valid,
        };
        reasons.extend(self.missing.iter().cloned());
        Answer::new(outcome, reasons)
    }

    /// `plk verify ref`: every move of the ref allowed, and its current value – `None` if it does not exist – the
    /// result of an allowed move.
    pub fn reference(&self, reference: &str, current: Option<&str>) -> Answer {
        let moves: Vec<&RefMove> = self.moves.iter().filter(|m| m.reference == reference).collect();
        let mut reasons: Vec<String> =
            moves.iter().filter_map(|m| m.allowed.as_ref().err().map(|why| format!("{}: {why}", m.event))).collect();
        let attested = moves.iter().rev().find(|m| m.allowed.is_ok()).is_some_and(|m| m.to.as_deref() == current);
        if !attested && (current.is_some() || !moves.is_empty()) {
            reasons.push(format!("its value {} is not the result of an allowed move", current.unwrap_or("(none)")));
        }
        let outcome = match (reasons.is_empty(), self.missing.is_empty()) {
            (true, _) => Outcome::Valid,
            (false, false) => Outcome::Undecidable,
            (false, true) => Outcome::Invalid,
        };
        reasons.extend(self.missing.iter().cloned());
        Answer::new(outcome, reasons)
    }

    /// The allowed moves that put `commit` on a ref the environment takes commits from.
    fn placing<'a>(&'a self, environment: &'a Environment, commit: &'a str) -> impl Iterator<Item = &'a RefMove> {
        self.moves.iter().filter(move |m| {
            m.allowed.is_ok() && m.to.as_deref() == Some(commit) && glob(&environment.commits, &m.reference)
        })
    }

    fn placed(&self, environment: &Environment, commit: &str) -> bool {
        self.placing(environment, commit).next().is_some()
    }

    /// The allowed moves the deployment `request` rests on: those that put its commit where its environment takes it.
    pub fn moves_behind(&self, request: &EventHash) -> Vec<&RefMove> {
        let Some((found, (_, rules))) = self.requests.get(request).zip(self.rules()) else { return Vec::new() };
        let environment = rules.environment(&found.environment);
        environment.into_iter().flat_map(|e| self.placing(e, &found.commit)).collect()
    }

    /// The deployments asked for, in the log's order.
    pub fn deployments(&self) -> Vec<Deployment> {
        let mut requests: Vec<_> = self.requests.iter().collect();
        requests.sort_by_key(|(_, request)| request.order);
        requests.into_iter().map(|(id, request)| self.view(id, request)).collect()
    }

    /// The deployment a `deployment_request` asked for.
    pub fn deployment(&self, request: &EventHash) -> Option<Deployment> {
        self.requests.get(request).map(|found| self.view(request, found))
    }

    fn view(&self, id: &EventHash, request: &Request) -> Deployment {
        let mut approvals: Vec<_> = self.approvals.iter().filter(|(_, a)| a.request == *id).collect();
        approvals.sort_by_key(|(_, approval)| approval.order);
        let given = |(event, a): (&EventHash, &Approval)| GivenApproval {
            event: *event,
            handle: a.handle.clone(),
            wall_ms: a.wall_ms,
            expires: a.expires.clone(),
            withdrawn: a.withdrawn,
        };
        Deployment {
            request: *id,
            environment: request.environment.clone(),
            commit: request.commit.clone(),
            run: request.run.clone(),
            requester: request.requester.clone(),
            wall_ms: request.wall_ms,
            approvals: approvals.into_iter().map(given).collect(),
            result: request.result,
        }
    }

    /// Whether a deployment of `commit` to `environment` could be approved at all: the rules in force have the
    /// environment, and an allowed move put the commit on a ref it takes. Why not, if not.
    pub fn deployable(&self, environment: &str, commit: &str) -> Result<(), String> {
        let Some((_, rules)) = self.rules() else { return Err("no rules".into()) };
        let Some(found) = rules.environment(environment) else {
            return Err(format!("no environment {environment:?} in the rules in force"));
        };
        match self.placed(found, commit) {
            true => Ok(()),
            false => Err(format!("{commit} was not put on a ref matching {} by an allowed move", found.commits)),
        }
    }

    /// Whether an approval by `handle` counts for the deployment `request`, as far as that depends on the person.
    /// Why not, if not.
    pub fn may_approve(&self, request: &EventHash, handle: &str) -> Result<(), String> {
        let Some(found) = self.requests.get(request) else { return Err("the log knows no such deployment".into()) };
        let Some((_, rules)) = self.rules() else { return Err("no rules".into()) };
        match rules.environment(&found.environment) {
            Some(environment) => may_approve(rules, &environment.approvals, &found.requester, handle),
            None => Err(format!("no environment {:?} in the rules in force", found.environment)),
        }
    }

    /// `plk verify deploy --request <id>` (RFC 0001, 9): at `now_ms`, the verifier's clock.
    pub fn deploy(&self, request: &EventHash, now_ms: u64) -> Answer {
        let undecidable = |why: String| Answer::new(Outcome::Undecidable, vec![why]);
        let invalid = |why: String| Answer::new(Outcome::Invalid, vec![why]);
        let Some(found) = self.requests.get(request) else {
            return match self.present.contains(request) {
                true => invalid(format!("the request {request} does not count")),
                false => undecidable(format!("the request {request} is not in the log")),
            };
        };
        let Some((_, rules)) = self.rules() else { return undecidable("no rules".into()) };
        let Some(environment) = rules.environment(&found.environment) else {
            return invalid(format!("no environment {:?} in the rules in force", found.environment));
        };
        let placed = self.placed(environment, &found.commit);
        let mut reasons = Vec::new();
        if !placed {
            reasons.push(format!(
                "{} was not put on a ref matching {} by an allowed move",
                found.commit, environment.commits
            ));
        }
        let rule = &environment.approvals;
        let valid_for = match environment.valid_for.as_deref().map(duration_ms) {
            Some(None) => return invalid("valid_for of the environment is not a duration".into()),
            Some(Some(ms)) => Some(ms),
            None => None,
        };
        let mut persons = BTreeSet::new();
        for (id, approval) in self.approvals.iter().filter(|(_, a)| a.request == *request) {
            let skip = |why: &str| format!("approval {id} by {} does not count: {why}", approval.handle);
            if approval.withdrawn {
                reasons.push(skip("withdrawn"));
            } else if self.compromised(&approval.key) {
                reasons.push(skip("its key is revoked as compromised"));
            } else if let Err(why) = may_approve(rules, rule, &found.requester, &approval.handle) {
                reasons.push(skip(&why));
            } else if approval.expires.as_deref().is_some_and(|e| rfc3339_ms(e).is_none_or(|e| e <= now_ms)) {
                reasons.push(skip("expired"));
            } else if valid_for.is_some() && approval.wall_ms > now_ms.saturating_add(CLOCK_SKEW_MS) {
                // Otherwise a clock set ahead would make it hold for longer than `valid_for`.
                reasons.push(skip("signed in the future"));
            } else if valid_for.is_some_and(|ms| approval.wall_ms.saturating_add(ms) < now_ms) {
                reasons.push(skip("older than valid_for"));
            } else {
                persons.insert(approval.handle.as_str());
            }
        }
        if (persons.len() as u32) < rule.threshold {
            reasons.push(format!("{} of {} approvals of {}", persons.len(), rule.threshold, rule.group));
        }
        match (placed && persons.len() as u32 >= rule.threshold, self.missing.is_empty()) {
            (true, _) => {
                let names: Vec<&str> = persons.into_iter().collect();
                Answer::new(Outcome::Valid, vec![format!("approved by {}", names.join(", "))])
            }
            (false, false) => {
                reasons.extend(self.missing.iter().cloned());
                Answer::new(Outcome::Undecidable, reasons)
            }
            (false, true) => Answer::new(Outcome::Invalid, reasons),
        }
    }
}

fn may_approve(rules: &RuleSet, rule: &Approvals, requester: &str, handle: &str) -> Result<(), String> {
    if !rules.in_group(&rule.group, handle) {
        return Err(format!("not in {}", rule.group));
    }
    if !rule.requester_counts && handle == requester {
        return Err("the requester does not count".into());
    }
    Ok(())
}

/// What [`Verifier::unchecked`] says of merges: who has the Git objects can check it, by [`RefMove::merges`].
pub const MERGES: &str = "whether a merge brings its proposal and nothing else";

/// How far a signer's clock may be ahead of the verifier's, where the age of an event matters: five minutes.
const CLOCK_SKEW_MS: u64 = 5 * 60 * 1000;

/// The kinds of RFC 0001; others are of a later version and skipped.
const KINDS: [&str; 20] = [
    "person",
    "key_added",
    "key_revoked",
    "key_link",
    "person_left",
    "work",
    "ref_update",
    "proposal",
    "proposal_head",
    "review",
    "review_withdrawn",
    "proposal_closed",
    "rules",
    "rules_approval",
    "deployment_request",
    "approval",
    "approval_withdrawn",
    "deployed",
    "check",
    "kernoid_head",
];

fn describe(problem: &Problem) -> String {
    match &problem.event {
        Some(event) => format!("{event}: {}", problem.text),
        None => problem.text.clone(),
    }
}
