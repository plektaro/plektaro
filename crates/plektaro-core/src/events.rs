// SPDX-License-Identifier: MIT
//! The kinds of events of a work (RFC 0001, 7) – what a device writes and the verifier reads. Each is the payload of an
//! event of kernoid's log: the members of its kind beside the frame (`type`, `kind`, `time`, `seq`, `prev`).
//!
//! Members a later version adds are kept by the log as they are (it stores the canonical bytes) and ignored here;
//! kinds this version does not know are skipped by the verifier.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::rules::RuleSet;

/// A device of a founder in the genesis event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Founder {
    /// The person's handle.
    pub handle: String,
    /// The device's name, to show.
    pub device: String,
    /// The device's hybrid verifying key, base64url without padding (1984 bytes).
    pub public: String,
}

/// A CI run that asks for a deployment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    /// The run's id in its CI system.
    pub id: String,
    /// Where to see it.
    pub url: String,
}

/// A file a job of a CI built, which a deployment is handed.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Built {
    /// The job that built it.
    pub job: String,
    /// The file's name.
    pub name: String,
    /// The SHA-256 of its bytes, in lower-case hexadecimal.
    pub sha256: String,
}

/// What happened – one kind of event with its members. Optional members are left out when absent; members whose
/// absence means something (`from`, `to`, `proposal`, `merged`) are written as `null`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Payload {
    /// A person joins.
    Person {
        /// 1–64 of `a-z`, `0-9`, `-`; unique in the work.
        handle: String,
        /// Shown, not used.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// Groups, shown; the rule set's `groups` are what rules use.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        groups: Option<Vec<String>>,
    },
    /// A device of a person, or of the work (`handle` `"work"`).
    KeyAdded {
        /// Whose device.
        handle: String,
        /// Its name, to show.
        device: String,
        /// Its hybrid verifying key, base64url without padding.
        public: String,
    },
    /// A key signs nothing more.
    KeyRevoked {
        /// The key's id, `sha256:…`.
        key: String,
        /// Why.
        reason: Revocation,
        /// With `compromised`: from when its events do not count, RFC 3339 in UTC.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
    },
    /// An outside key of a person, for display.
    KeyLink {
        /// The person's key that links it.
        key: String,
        /// An SSH public key.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ssh: Option<String>,
        /// An OpenPGP public key.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        openpgp: Option<String>,
    },
    /// A person acts no more; their past events stay valid.
    PersonLeft {
        /// Who.
        handle: String,
    },
    /// The genesis: the first event of the log; its id is the work's id.
    Work {
        /// The work's name.
        name: String,
        /// The founders with their first keys.
        founders: Vec<Founder>,
        /// The first rule set.
        rules: RuleSet,
    },
    /// A ref was moved.
    RefUpdate {
        /// The ref, e.g. `refs/heads/main`.
        #[serde(rename = "ref")]
        reference: String,
        /// Where it stood, `git:…`, or `null` for a new ref.
        from: Option<String>,
        /// Where it stands, `git:…`, or `null` for a deletion.
        to: Option<String>,
        /// Who pushed, when a key of the work signs.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
        /// The proposal this move merges.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proposal: Option<String>,
    },
    /// Someone asks to bring `from` into `into`.
    Proposal {
        /// What it is about.
        title: String,
        /// The ref to bring in.
        from: String,
        /// The ref to bring it into.
        into: String,
        /// The commit it stands at.
        head: String,
    },
    /// A proposal stands at another commit.
    ProposalHead {
        /// The proposal's id.
        proposal: String,
        /// The commit.
        head: String,
    },
    /// A verdict on exactly one commit.
    Review {
        /// The proposal's id, or `null` for a commit reviewed outside a proposal.
        proposal: Option<String>,
        /// The commit.
        head: String,
        /// The verdict.
        verdict: Verdict,
        /// What the reviewer says.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
    /// A verdict no longer stands.
    ReviewWithdrawn {
        /// The review's id.
        review: String,
    },
    /// A proposal is done.
    ProposalClosed {
        /// The proposal's id.
        proposal: String,
        /// The merge commit, or `null`.
        merged: Option<String>,
    },
    /// A new rule set is proposed.
    Rules {
        /// From 1, one more than the set it replaces.
        version: u32,
        /// The id of the `rules` or `work` event whose rule set it replaces. (`prev` in the RFC's first draft – a member
        /// of the frame, which a kind may not use.)
        replaces: String,
        /// The rule set.
        set: RuleSet,
    },
    /// The signer agrees to a rule set.
    RulesApproval {
        /// The id of the `rules` event.
        rules: String,
    },
    /// A deployment is asked for.
    DeploymentRequest {
        /// The environment's name.
        environment: String,
        /// The commit, `git:…`.
        commit: String,
        /// The CI run that asks.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run: Option<Run>,
        /// The person behind the run, when a key of the work signs (OPEN in RFC 0001: proposed member).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
        /// The files it is handed: an approval is of these, too.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        results: Vec<Built>,
    },
    /// The signer approves a deployment request.
    Approval {
        /// The request's id.
        request: String,
        /// Until when it holds, RFC 3339 in UTC.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expires: Option<String>,
    },
    /// An approval no longer stands.
    ApprovalWithdrawn {
        /// The approval's id.
        approval: String,
    },
    /// What came of a deployment, signed by the runner.
    Deployed {
        /// The request's id.
        request: String,
        /// The result.
        result: Outcome,
    },
    /// How a check of a commit – a job of a CI – ended, signed by a key of the work.
    Check {
        /// The commit, `git:…`.
        commit: String,
        /// The check's name, as `protect.checks` has it.
        name: String,
        /// The result; one that never ran, or was stopped, failed.
        result: Outcome,
        /// The CI run it was part of.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run: Option<Run>,
        /// The ref the commit was to be brought into, if the check was of that – a pull request, not the commit alone:
        /// the result counts for moves of this ref only.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        into: Option<String>,
    },
    /// The refs stand at these commits, and the rules begin here (RFC 0003) – not that anyone reviewed what came before.
    /// It takes effect once as many persons agree as a change of the rules needs; the signer counts as one.
    Baseline {
        /// Where each ref stands, by its full name.
        refs: BTreeMap<String, Stand>,
        /// Shown – such as where the repository came from.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// The signer agrees to a baseline.
    BaselineApproval {
        /// The id of the `baseline` event.
        baseline: String,
    },
    /// What the signer has of the log, now (KPR 0013, 3): a checkpoint of the log as it was before this
    /// event – a server writes one with every push. A copy that lacks what a head names is not complete, and a device
    /// that holds a head finds out when it is shown an older copy.
    #[serde(rename = "kernoid_head")]
    Head {
        /// The number of events.
        count: u64,
        /// The root of the Merkle tree over the events' ids (RFC 9162), `sha256:…`.
        root: String,
        /// The last event of each device's chain: device → `{"seq": …, "event": "sha256:…"}`.
        heads: BTreeMap<String, ChainEnd>,
    },
}

/// Where a ref stands, as a baseline says it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stand {
    /// What it stands at, `git:…`: a commit, or a tag's object.
    pub at: String,
    /// The last allowed `ref_update` of the ref in the log the signer had, or `null` if there is none. If another came
    /// before the baseline takes effect, it lapses for this ref.
    pub after: Option<String>,
}

/// The last event of a device's chain, as a head names it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChainEnd {
    /// Its position in the chain.
    pub seq: u64,
    /// Its id, `sha256:…`.
    pub event: String,
}

impl Payload {
    /// The head of what `log` holds.
    pub fn head_of(log: &kernoid_core::log::Log) -> Self {
        let checkpoint = kernoid_core::log::checkpoint::Checkpoint::of(log);
        let heads = checkpoint
            .heads
            .iter()
            .map(|(device, end)| (device.to_string(), ChainEnd { seq: end.seq, event: end.event.to_string() }))
            .collect();
        Payload::Head { count: checkpoint.count, root: checkpoint.root.to_string(), heads }
    }
}

/// Why a key was revoked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Revocation {
    /// The device is gone.
    Lost,
    /// Someone else may hold the key: its events from `from` on do not count.
    Compromised,
    /// The device is no longer used.
    Retired,
}

/// A reviewer's verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// The commit may go in.
    Approve,
    /// It may not, as it is.
    Changes,
    /// Neither.
    Comment,
}

/// What came of a deployment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// It is deployed.
    Done,
    /// It is not.
    Failed,
}

/// Whether a handle is valid: 1–64 of `a-z`, `0-9` and `-`.
pub fn valid_handle(handle: &str) -> bool {
    (1..=64).contains(&handle.len())
        && handle.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Whether a baseline may name this ref: a full name, and none of plektaro's own.
pub fn valid_baseline_ref(name: &str) -> bool {
    name.strip_prefix("refs/").is_some_and(|rest| !rest.is_empty() && !rest.starts_with("plektaro/"))
        && !name.contains("..")
        && !name.contains(|c: char| c.is_whitespace() || c.is_control())
}

/// Whether text is a Git object id in SHA-256 as events write it: `git:` and 64 lower-case hexadecimal digits.
pub fn valid_git_id(text: &str) -> bool {
    text.strip_prefix("git:")
        .is_some_and(|hex| hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
}
