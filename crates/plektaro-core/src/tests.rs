// SPDX-License-Identifier: MIT
//! The example of RFC 0001, 15, and what must not pass.

use crate::{
    events::{Built, Founder, Outcome as Reported, Payload, Revocation, Stand, Verdict},
    log::{Device, LogError, WorkLog, id_of_path, path_of},
    rules::RuleSet,
    verify::{Outcome, Verifier},
};
use kernoid_core::log::EventHash;

pub(crate) const C: &str = "git:9f3c000000000000000000000000000000000000000000000000000000000001";
pub(crate) const D: &str = "git:9f3c000000000000000000000000000000000000000000000000000000000002";
pub(crate) const HOUR: u64 = 3_600_000;

fn rules() -> RuleSet {
    serde_json::from_str(
        r#"{
        "rules": {"group": "maintainers", "threshold": 2},
        "members": {"group": "maintainers"},
        "groups": {"maintainers": ["ada", "lin"], "release": ["ada", "lin", "sam"], "ops": ["kim", "lin"]},
        "protect": [
            {"refs": "refs/heads/main", "push": {"group": "maintainers"},
             "reviews": {"group": "maintainers", "threshold": 1}},
            {"refs": "refs/tags/v*", "push": {"group": "release", "threshold": 2}}
        ],
        "environment": [{"name": "production", "commits": "refs/tags/v*",
                         "approvals": {"group": "ops", "threshold": 1}, "valid_for": "PT1H"}]
    }"#,
    )
    .unwrap()
}

/// A work with its persons and devices: ada and lin found it, sam and kim join, a runner of the work.
pub(crate) struct World {
    pub(crate) log: WorkLog,
    pub(crate) ada: Device,
    pub(crate) lin: Device,
    pub(crate) sam: Device,
    pub(crate) kim: Device,
    pub(crate) runner: Device,
    pub(crate) now: u64,
}

impl World {
    pub(crate) fn new() -> Self {
        let (mut ada, lin) = (Device::from_seed([1; 32]), Device::from_seed([2; 32]));
        let (sam, kim, runner) = (Device::from_seed([3; 32]), Device::from_seed([4; 32]), Device::from_seed([5; 32]));
        let founder = |handle: &str, device: &Device| Founder {
            handle: handle.into(),
            device: format!("{handle}'s laptop"),
            public: device.public(),
        };
        let mut log = WorkLog::new();
        let genesis = Payload::Work {
            name: "plektaro".into(),
            founders: vec![founder("ada", &ada), founder("lin", &lin)],
            rules: rules(),
        };
        ada.write(&mut log, 1_000, &genesis).unwrap();
        let mut world = World { log, ada, lin, sam, kim, runner, now: 1_000 };
        for handle in ["sam", "kim"] {
            world.by("ada", Payload::Person { handle: handle.into(), name: None, groups: None });
        }
        for (handle, public) in
            [("sam", world.sam.public()), ("kim", world.kim.public()), ("work", world.runner.public())]
        {
            world.by("ada", Payload::KeyAdded { handle: handle.into(), device: "a device".into(), public });
        }
        world
    }

    pub(crate) fn by(&mut self, who: &str, payload: Payload) -> EventHash {
        self.now += 1_000;
        let device = match who {
            "ada" => &mut self.ada,
            "lin" => &mut self.lin,
            "sam" => &mut self.sam,
            "kim" => &mut self.kim,
            "runner" => &mut self.runner,
            _ => unreachable!(),
        };
        device.write(&mut self.log, self.now, &payload).unwrap()
    }

    pub(crate) fn tag(&mut self, who: &str, to: &str) -> EventHash {
        let payload = Payload::RefUpdate {
            reference: "refs/tags/v1.2.0".into(),
            from: None,
            to: Some(to.into()),
            by: None,
            proposal: None,
        };
        self.by(who, payload)
    }

    pub(crate) fn review(&mut self, who: &str, head: &str, verdict: Verdict) -> EventHash {
        self.by(who, Payload::Review { proposal: None, head: head.into(), verdict, text: None })
    }

    pub(crate) fn request(&mut self) -> EventHash {
        let payload = Payload::DeploymentRequest {
            environment: "production".into(),
            commit: C.into(),
            run: None,
            by: Some("sam".into()),
            results: Vec::new(),
        };
        self.by("runner", payload)
    }

    pub(crate) fn approve(&mut self, who: &str, request: EventHash) -> EventHash {
        self.by(who, Payload::Approval { request: request.to_string(), expires: None })
    }
}

#[test]
fn the_example_of_the_rfc_holds() {
    let mut world = World::new();
    world.review("ada", C, Verdict::Approve);
    world.tag("sam", C);
    let request = world.request();
    world.approve("kim", request);

    let verifier = Verifier::new(&world.log);
    assert_eq!(verifier.log().outcome, Outcome::Valid, "{:?}", verifier.log().reasons);
    assert_eq!(verifier.work().unwrap().1, "plektaro");
    assert_eq!(verifier.reference("refs/tags/v1.2.0", Some(C)).outcome, Outcome::Valid);
    let deploy = verifier.deploy(&request, world.now + 1_000);
    assert_eq!(deploy.outcome, Outcome::Valid, "{:?}", deploy.reasons);
    assert_eq!(deploy.reasons, vec!["approved by kim".to_owned()]);

    // The same copy, read back from the files of refs/plektaro/log, verifies the same.
    let mut copy = WorkLog::new();
    for (path, content) in world.log.files() {
        let (id, new) = copy.insert(&content).unwrap();
        assert!(new && id_of_path(&path) == Some(id) && path == path_of(&id));
    }
    assert_eq!(Verifier::new(&copy).deploy(&request, world.now + 1_000).outcome, Outcome::Valid);
    assert_eq!(copy.merge(&world.log).unwrap(), 0, "a union with itself adds nothing");
}

#[test]
fn a_deployment_needs_a_fresh_approval_of_the_group_and_not_the_requester() {
    let mut world = World::new();
    world.review("ada", C, Verdict::Approve);
    world.tag("sam", C);
    let request = world.request();
    let verifier = Verifier::new(&world.log);
    assert_eq!(verifier.deploy(&request, world.now).outcome, Outcome::Invalid, "no approval yet");

    world.approve("sam", request);
    let answer = Verifier::new(&world.log).deploy(&request, world.now);
    assert_eq!(answer.outcome, Outcome::Invalid);
    assert!(answer.reasons.iter().any(|r| r.contains("not in ops")), "{:?}", answer.reasons);

    let approval = world.approve("kim", request);
    let at = world.now;
    assert_eq!(Verifier::new(&world.log).deploy(&request, at + HOUR - 1).outcome, Outcome::Valid);
    let late = Verifier::new(&world.log).deploy(&request, at + HOUR + 1);
    assert_eq!(late.outcome, Outcome::Invalid, "older than valid_for");
    assert!(late.reasons.iter().any(|r| r.contains("valid_for")), "{:?}", late.reasons);

    world.by("kim", Payload::ApprovalWithdrawn { approval: approval.to_string() });
    assert_eq!(Verifier::new(&world.log).deploy(&request, world.now).outcome, Outcome::Invalid, "withdrawn");
}

#[test]
fn the_requester_and_a_compromised_key_do_not_count() {
    let mut world = World::new();
    world.review("ada", C, Verdict::Approve);
    world.tag("sam", C);
    let payload = Payload::DeploymentRequest {
        environment: "production".into(),
        commit: C.into(),
        run: None,
        by: Some("lin".into()),
        results: Vec::new(),
    };
    let request = world.by("runner", payload);
    world.approve("lin", request);
    let answer = Verifier::new(&world.log).deploy(&request, world.now);
    assert!(answer.reasons.iter().any(|r| r.contains("requester")), "{:?}", answer.reasons);

    world.approve("kim", request);
    assert_eq!(Verifier::new(&world.log).deploy(&request, world.now).outcome, Outcome::Valid);
    let kim = world.kim.key_id().to_string();
    world.by("ada", Payload::KeyRevoked { key: kim, reason: Revocation::Compromised, from: None });
    let answer = Verifier::new(&world.log).deploy(&request, world.now);
    assert_eq!(answer.outcome, Outcome::Invalid, "{:?}", answer.reasons);
    assert!(answer.reasons.iter().any(|r| r.contains("compromised")), "{:?}", answer.reasons);
}

#[test]
fn a_tag_needs_two_persons_of_release_and_the_value_must_be_attested() {
    let mut world = World::new();
    world.tag("sam", C);
    let verifier = Verifier::new(&world.log);
    assert_eq!(verifier.log().outcome, Outcome::Invalid);
    assert!(verifier.problems()[0].text.contains("1 of 2 persons of release"), "{:?}", verifier.problems());
    assert_eq!(verifier.reference("refs/tags/v1.2.0", Some(C)).outcome, Outcome::Invalid);

    let mut world = World::new();
    world.review("lin", C, Verdict::Approve);
    world.tag("sam", C);
    let verifier = Verifier::new(&world.log);
    assert_eq!(verifier.reference("refs/tags/v1.2.0", Some(C)).outcome, Outcome::Valid);
    let moved = verifier.reference("refs/tags/v1.2.0", Some(D));
    assert_eq!(moved.outcome, Outcome::Invalid, "the ref stands where no allowed move put it");
    assert_eq!(verifier.reference("refs/heads/topic", None).outcome, Outcome::Valid, "never moved, not there");

    // Kim is no person of release: the tag is not allowed, and a deployment of its commit is not either.
    let mut world = World::new();
    world.review("ada", C, Verdict::Approve);
    world.tag("kim", C);
    let request = world.request();
    world.approve("lin", request);
    let answer = Verifier::new(&world.log).deploy(&request, world.now);
    assert_eq!(answer.outcome, Outcome::Invalid);
    assert!(answer.reasons.iter().any(|r| r.contains("allowed move")), "{:?}", answer.reasons);
}

#[test]
fn main_moves_by_a_maintainer_or_a_reviewed_proposal() {
    let mut world = World::new();
    let main = |to: &str, proposal: Option<EventHash>| Payload::RefUpdate {
        reference: "refs/heads/main".into(),
        from: None,
        to: Some(to.into()),
        by: None,
        proposal: proposal.map(|p| p.to_string()),
    };
    world.by("sam", main(C, None));
    let proposal = world.by(
        "sam",
        Payload::Proposal {
            title: "Fix".into(),
            from: "refs/heads/fix".into(),
            into: "refs/heads/main".into(),
            head: D.into(),
        },
    );
    world.by(
        "ada",
        Payload::Review { proposal: Some(proposal.to_string()), head: D.into(), verdict: Verdict::Changes, text: None },
    );
    world.by("sam", main(D, Some(proposal)));
    world.by(
        "ada",
        Payload::Review { proposal: Some(proposal.to_string()), head: D.into(), verdict: Verdict::Approve, text: None },
    );
    world.by("sam", main(D, Some(proposal)));

    let moves = Verifier::new(&world.log).moves().to_vec();
    assert!(moves[0].allowed.as_ref().unwrap_err().contains("sam is not in maintainers"));
    assert!(moves[1].allowed.as_ref().unwrap_err().contains("asks for changes"), "{:?}", moves[1].allowed);
    assert_eq!(moves[2].allowed, Ok(()), "the later verdict replaces the earlier one");
}

fn proposal_of(head: &str) -> Payload {
    let (from, into) = ("refs/heads/fix".into(), "refs/heads/main".into());
    Payload::Proposal { title: "Fix".into(), from, into, head: head.into() }
}

fn review(proposal: Option<EventHash>, head: &str, verdict: Verdict) -> Payload {
    Payload::Review { proposal: proposal.map(|p| p.to_string()), head: head.into(), verdict, text: None }
}

#[test]
fn a_comment_changes_no_verdict() {
    let mut world = World::new();
    let proposal = world.by("sam", proposal_of(D));
    let may = |world: &World| Verifier::new(&world.log).may_merge("refs/heads/main", D, "sam", Some(&proposal));

    world.by("lin", review(Some(proposal), D, Verdict::Approve));
    world.by("ada", review(Some(proposal), D, Verdict::Changes));
    world.by("ada", review(Some(proposal), D, Verdict::Comment));
    assert!(may(&world).unwrap_err().contains("asks for changes"), "the objection stands");
    let approval = world.by("ada", review(Some(proposal), D, Verdict::Approve));
    assert_eq!(may(&world), Ok(()));
    world.by("ada", Payload::ReviewWithdrawn { review: approval.to_string() });
    assert!(may(&world).unwrap_err().contains("asks for changes"), "what was said before counts again");

    let mut world = World::new();
    let proposal = world.by("sam", proposal_of(D));
    world.by("lin", review(Some(proposal), D, Verdict::Approve));
    world.by("lin", review(Some(proposal), D, Verdict::Comment));
    let verifier = Verifier::new(&world.log);
    assert_eq!(verifier.may_merge("refs/heads/main", D, "sam", Some(&proposal)), Ok(()), "the approval stands");
}

#[test]
fn a_push_counts_the_last_verdict_of_each_person() {
    let mut world = World::new();
    let push = |world: &mut World| {
        let tag = Payload::RefUpdate {
            reference: "refs/tags/v1".into(),
            from: None,
            to: Some(C.into()),
            by: None,
            proposal: None,
        };
        world.by("sam", tag);
        Verifier::new(&world.log).moves().last().unwrap().allowed.clone()
    };
    assert!(push(&mut world).is_err());
    world.by("ada", review(None, C, Verdict::Approve));
    assert_eq!(push(&mut world), Ok(()));
    world.by("ada", review(None, C, Verdict::Comment));
    assert_eq!(push(&mut world), Ok(()), "a comment changes nothing");
    let changes = world.by("ada", review(None, C, Verdict::Changes));
    assert_eq!(push(&mut world), Err("1 of 2 persons of release".into()), "ada no longer agrees");
    world.by("lin", review(None, C, Verdict::Approve));
    assert_eq!(push(&mut world), Ok(()), "an objection is no veto on a push");
    world.by("lin", review(None, C, Verdict::Changes));
    world.by("ada", Payload::ReviewWithdrawn { review: changes.to_string() });
    assert_eq!(push(&mut world), Ok(()), "ada's approval counts again");
}

#[test]
fn rules_change_with_the_consent_of_the_rules_in_force() {
    let mut world = World::new();
    let genesis = *Verifier::new(&world.log).work().unwrap().0;
    let mut stricter = rules();
    stricter.environments[0].approvals.threshold = 2;
    let proposed = world.by("ada", Payload::Rules { version: 2, replaces: genesis.to_string(), set: stricter.clone() });
    world.by("ada", Payload::RulesApproval { rules: proposed.to_string() });
    assert_eq!(Verifier::new(&world.log).rules().unwrap().0, &genesis, "one of two maintainers");
    world.by("sam", Payload::RulesApproval { rules: proposed.to_string() });
    assert_eq!(Verifier::new(&world.log).rules().unwrap().0, &genesis, "sam is no maintainer");
    world.by("lin", Payload::RulesApproval { rules: proposed.to_string() });
    let verifier = Verifier::new(&world.log);
    assert_eq!(verifier.rules().unwrap(), (&proposed, &stricter));
    assert_eq!(verifier.problems().len(), 1, "sam's approval: {:?}", verifier.problems());
}

#[test]
fn forged_and_foreign_records_do_not_count() {
    let mut world = World::new();
    let mut mallory = Device::from_seed([9; 32]);
    // Mallory writes into the same log with a key the work does not know.
    mallory
        .write(&mut world.log, world.now + 1, &Payload::Person { handle: "eve".into(), name: None, groups: None })
        .unwrap();
    let verifier = Verifier::new(&world.log);
    assert_eq!(verifier.log().outcome, Outcome::Invalid);
    assert!(verifier.problems().iter().any(|p| p.text.contains("key the work does not know")));

    // A record changed after signing is refused when it is verified.
    let mut world = World::new();
    let (path, content) = world.log.files().last().unwrap();
    let text = String::from_utf8(content).unwrap().replace("a device", "another device");
    let mut copy = WorkLog::new();
    for (other, content) in world.log.files() {
        if other != path {
            copy.insert(&content).unwrap();
        }
    }
    copy.insert(text.as_bytes()).unwrap();
    let verifier = Verifier::new(&copy);
    assert!(verifier.problems().iter().any(|p| p.text.contains("signature is not valid")), "{:?}", verifier.problems());

    // A sam who was never added cannot be the founder's key either: a log without its genesis cannot be decided.
    let mut lonely = WorkLog::new();
    world.sam.write(&mut lonely, 1, &Payload::Person { handle: "x".into(), name: None, groups: None }).unwrap();
    assert_eq!(Verifier::new(&lonely).log().outcome, Outcome::Undecidable);
    assert_eq!(Verifier::new(&WorkLog::new()).log().outcome, Outcome::Undecidable);

    // The same event signed twice in different bytes is a conflict, not a second record.
    let (_, content) = world.log.files().next().unwrap();
    let mut json: serde_json::Value = serde_json::from_slice(&content).unwrap();
    json["sig"] = "AAAA".into();
    assert!(matches!(world.log.insert(json.to_string().as_bytes()), Err(LogError::Conflict(_))));
    world.by("ada", Payload::PersonLeft { handle: "sam".into() });
}

#[test]
fn heads_show_what_a_copy_lacks() {
    let mut world = World::new();
    let older = world.log.clone();
    let tag = world.by("ada", Payload::Person { handle: "eve".into(), name: None, groups: None });
    let head = Payload::head_of(world.log.events());
    let signed = world.by("runner", head);
    let verifier = Verifier::new(&world.log);
    assert_eq!(verifier.log().outcome, Outcome::Valid, "{:?}", verifier.log().reasons);
    let heads = verifier.heads();
    assert_eq!((heads.len(), heads[0].event, heads[0].by.as_str()), (1, signed, "work"));
    assert!(heads[0].lacking(&world.log).is_empty());
    // An older copy – withheld, or rolled back – lacks what the head names.
    let lacking = heads[0].lacking(&older);
    assert_eq!(lacking.len(), 1, "{lacking:?}");
    assert!(lacking[0].contains("a head of work"), "{lacking:?}");
    // A copy that holds the head but not the event before it is not complete.
    let mut copy = WorkLog::new();
    for (path, json) in world.log.files() {
        if path != path_of(&tag) {
            copy.insert(&json).unwrap();
        }
    }
    let answer = Verifier::new(&copy).log();
    assert_eq!(answer.outcome, Outcome::Undecidable, "{:?}", answer.reasons);
    assert!(answer.reasons.iter().any(|r| r.contains("a head of work")), "{:?}", answer.reasons);
}

#[test]
fn deployments_are_listed_with_their_approvals_and_result() {
    let mut world = World::new();
    let first = world.request();
    let verifier = Verifier::new(&world.log);
    assert!(verifier.deployable("production", C).unwrap_err().contains("refs/tags/v*"), "no tag yet");
    world.review("ada", C, Verdict::Approve);
    world.tag("sam", C);
    let second = world.request();
    let approval = world.approve("kim", second);
    world.approve("lin", second);
    world.by("kim", Payload::ApprovalWithdrawn { approval: approval.to_string() });

    let verifier = Verifier::new(&world.log);
    assert_eq!(verifier.deployable("production", C), Ok(()));
    assert!(verifier.deployable("staging", C).unwrap_err().contains("no environment"));
    assert_eq!(verifier.may_approve(&second, "kim"), Ok(()));
    assert!(verifier.may_approve(&second, "sam").unwrap_err().contains("not in ops"));
    let found = verifier.deployments();
    assert_eq!(found.iter().map(|d| d.request).collect::<Vec<_>>(), [first, second]);
    let approvals: Vec<_> = found[1].approvals.iter().map(|a| (a.handle.as_str(), a.withdrawn)).collect();
    assert_eq!(approvals, [("kim", true), ("lin", false)]);
    assert_eq!((found[1].requester.as_str(), found[1].result), ("sam", None));

    // Only a device of the work reports, and only what was asked for.
    let done = |request: EventHash| Payload::Deployed { request: request.to_string(), result: Reported::Done };
    world.by("ada", done(second));
    assert_eq!(Verifier::new(&world.log).deployment(&second).unwrap().result, None);
    world.by("runner", done(second));
    world.by("runner", done(approval));
    let verifier = Verifier::new(&world.log);
    assert_eq!(verifier.deployment(&second).unwrap().result, Some(Reported::Done));
    assert_eq!(verifier.problems().len(), 2, "{:?}", verifier.problems());
}

#[test]
fn an_approval_from_the_future_does_not_outlive_valid_for() {
    let mut world = World::new();
    world.review("ada", C, Verdict::Approve);
    world.tag("sam", C);
    let request = world.request();
    let real = world.now;
    world.now += 48 * HOUR;
    world.approve("kim", request);
    let answer = Verifier::new(&world.log).deploy(&request, real);
    assert_eq!(answer.outcome, Outcome::Invalid);
    assert!(answer.reasons.iter().any(|r| r.contains("in the future")), "{:?}", answer.reasons);
}

/// A work whose main asks for the check `test`, moved directly by maintainers or by merges one of them approved.
fn with_checks() -> World {
    let mut world = World::new();
    let mut set = rules();
    set.protect[0].checks = vec!["test".into()];
    let replaces = Verifier::new(&world.log).rules().unwrap().0.to_string();
    let proposed = world.by("ada", Payload::Rules { version: 2, replaces, set });
    for who in ["ada", "lin"] {
        world.by(who, Payload::RulesApproval { rules: proposed.to_string() });
    }
    world
}

fn check(name: &str, commit: &str, result: Reported) -> Payload {
    Payload::Check { commit: commit.into(), name: name.into(), result, run: None, into: None }
}

/// The result of a check of a pull request into `into`.
fn check_into(into: &str, commit: &str, result: Reported) -> Payload {
    let into = Some(into.to_owned());
    Payload::Check { commit: commit.into(), name: "test".into(), result, run: None, into }
}

#[test]
fn a_merge_needs_the_checks_of_its_head() {
    const MAIN: &str = "refs/heads/main";
    let mut world = with_checks();
    let from = "refs/heads/feature".into();
    let proposal = world.by("sam", Payload::Proposal { title: "A".into(), from, into: MAIN.into(), head: C.into() });
    let verdict = Verdict::Approve;
    world.by("lin", Payload::Review { proposal: Some(proposal.to_string()), head: C.into(), verdict, text: None });
    // The reviews are there; the check decides, for whoever merges – maintainers, who may push, too.
    let refused = |world: &World, why: &str| {
        for who in ["sam", "ada"] {
            let said = Verifier::new(&world.log).may_merge(MAIN, C, who, Some(&proposal)).unwrap_err();
            assert!(said.contains(why), "{who}: {said}");
        }
    };
    refused(&world, "the check test has no result");
    world.by("runner", check("other", C, Reported::Done));
    world.by("runner", check("test", D, Reported::Done));
    refused(&world, "the check test has no result");
    world.by("runner", check("test", C, Reported::Failed));
    refused(&world, "the check test failed");
    // The last result counts.
    world.by("runner", check("test", C, Reported::Done));
    let verifier = Verifier::new(&world.log);
    assert_eq!(verifier.may_merge(MAIN, C, "sam", Some(&proposal)), Ok(()));
    assert_eq!(verifier.checks(MAIN, C), [("test".to_owned(), Some(Reported::Done))]);
    // Of another head nothing is known: neither the check nor a review.
    let said = verifier.may_merge(MAIN, &C.replace('9', "8"), "sam", Some(&proposal)).unwrap_err();
    assert!(said.contains("the check test has no result") && said.contains("0 of 1 reviews"), "{said}");

    // A merge is judged by what was known when it was signed.
    let to = Some("git:9f3c000000000000000000000000000000000000000000000000000000000003".to_owned());
    let merge = Payload::RefUpdate {
        reference: MAIN.into(),
        from: None,
        to: to.clone(),
        by: Some("sam".into()),
        proposal: Some(proposal.to_string()),
    };
    world.by("runner", merge);
    world.by("runner", check("test", C, Reported::Failed));
    let verifier = Verifier::new(&world.log);
    assert_eq!(verifier.log().outcome, Outcome::Valid, "{:?}", verifier.log().reasons);
    assert_eq!(verifier.reference(MAIN, to.as_deref()).outcome, Outcome::Valid);
}

#[test]
fn a_direct_move_needs_the_checks_of_its_commit() {
    let mut world = with_checks();
    let push = |world: &mut World| {
        let reference = "refs/heads/main".to_owned();
        let moved = Payload::RefUpdate { reference, from: None, to: Some(C.into()), by: None, proposal: None };
        world.by("ada", moved);
        Verifier::new(&world.log).moves().last().unwrap().allowed.clone()
    };
    assert!(push(&mut world).unwrap_err().contains("the check test has no result"));
    // A person's word is no result of a check.
    world.by("ada", check("test", C, Reported::Done));
    assert!(push(&mut world).unwrap_err().contains("the check test has no result"));
    world.by("runner", check("test", C, Reported::Done));
    assert_eq!(push(&mut world), Ok(()));
}

#[test]
fn a_check_of_a_pull_request_counts_for_its_target_only() {
    const MAIN: &str = "refs/heads/main";
    let mut world = with_checks();
    let state = |world: &World| Verifier::new(&world.log).checks(MAIN, C)[0].1;
    world.by("runner", check_into("refs/heads/other", C, Reported::Done));
    assert_eq!(state(&world), None);
    assert!(Verifier::new(&world.log).may_merge(MAIN, C, "ada", None).is_err());
    world.by("runner", check_into(MAIN, C, Reported::Done));
    assert_eq!(state(&world), Some(Reported::Done));
    // What fails elsewhere does not matter here; of the commit alone it does, whichever came last.
    world.by("runner", check_into("refs/heads/other", C, Reported::Failed));
    assert_eq!(state(&world), Some(Reported::Done));
    world.by("runner", check("test", C, Reported::Failed));
    world.by("runner", check_into(MAIN, C, Reported::Done));
    assert_eq!(state(&world), Some(Reported::Failed));
    world.by("runner", check("test", C, Reported::Done));
    assert_eq!(state(&world), Some(Reported::Done));
}

/// A move of `reference`, signed by the runner for ada.
fn move_of(reference: &str, from: Option<&str>, to: Option<&str>) -> Payload {
    let [from, to] = [from, to].map(|id| id.map(str::to_owned));
    Payload::RefUpdate { reference: reference.into(), from, to, by: Some("ada".into()), proposal: None }
}

fn baseline(reference: &str, at: &str, after: Option<EventHash>) -> Payload {
    let stand = Stand { at: at.into(), after: after.map(|a| a.to_string()) };
    Payload::Baseline { refs: [(reference.to_owned(), stand)].into(), note: None }
}

fn agree(baseline: EventHash) -> Payload {
    Payload::BaselineApproval { baseline: baseline.to_string() }
}

const E: &str = "git:9f3c000000000000000000000000000000000000000000000000000000000003";
const MAIN: &str = "refs/heads/main";

#[test]
fn a_move_from_elsewhere_is_a_gap_until_a_baseline() {
    let mut world = World::new();
    let main = |world: &World, at: &str| Verifier::new(&world.log).reference(MAIN, Some(at));
    // The repository had C before the work was founded.
    let adopted = main(&world, C);
    assert!(adopted.outcome == Outcome::Invalid && adopted.reasons.iter().any(|r| r.contains("plk adopt")));
    // An allowed move from there does not hide that.
    let moved = world.by("runner", move_of(MAIN, Some(C), Some(D)));
    let gap = main(&world, D);
    assert!(gap.outcome == Outcome::Invalid && gap.reasons[0].contains("a gap"), "{:?}", gap.reasons);

    // Two persons agree to rule sets here, so two to a baseline. The runner's word counts for nothing.
    let stated = world.by("ada", baseline(MAIN, D, Some(moved)));
    let waits = main(&world, D);
    assert!(waits.outcome == Outcome::Invalid && waits.reasons.iter().any(|r| r.contains("1 of 2")));
    world.by("ada", agree(stated));
    assert_eq!(main(&world, D).outcome, Outcome::Invalid, "one person, twice");
    world.by("lin", agree(stated));
    let valid = main(&world, D);
    assert_eq!(valid.outcome, Outcome::Valid, "{:?}", valid.reasons);
    assert!(valid.reasons[0].contains("agreed by ada and lin"), "{:?}", valid.reasons);
    assert!(valid.reasons.iter().any(|r| r.contains("0 moves that were not allowed, 1 gaps")), "{:?}", valid.reasons);
    assert_eq!(Verifier::new(&world.log).log().outcome, Outcome::Valid);

    // From there on the chain holds, and a commit put there past the log shows again.
    world.by("runner", move_of(MAIN, Some(D), Some(E)));
    assert_eq!(main(&world, E).outcome, Outcome::Valid);
    assert_eq!(main(&world, D).outcome, Outcome::Invalid, "set back past the log");
    world.by("runner", move_of(MAIN, Some(C), Some(D)));
    assert_eq!(main(&world, D).outcome, Outcome::Invalid);
}

#[test]
fn a_baseline_lapses_when_the_ref_moved_first() {
    let mut world = World::new();
    let stated = world.by("ada", baseline(MAIN, C, None));
    let moved = world.by("runner", move_of(MAIN, Some(C), Some(D)));
    world.by("lin", agree(stated));
    let verifier = Verifier::new(&world.log);
    let answer = verifier.reference(MAIN, Some(D));
    assert_eq!(answer.outcome, Outcome::Invalid);
    assert!(answer.reasons.iter().any(|r| r.contains("lapsed")), "{:?}", answer.reasons);
    assert_eq!(verifier.log().outcome, Outcome::Valid, "coming too late is nothing wrong");
    // Another one, of what is there now.
    let again = world.by("lin", baseline(MAIN, D, Some(moved)));
    world.by("ada", agree(again));
    assert_eq!(Verifier::new(&world.log).reference(MAIN, Some(D)).outcome, Outcome::Valid);
    // One that follows an event the copy does not have: it cannot be told.
    let mut world = World::new();
    let stated = world.by("ada", baseline(MAIN, C, Some(moved)));
    world.by("lin", agree(stated));
    assert_eq!(Verifier::new(&world.log).reference(MAIN, Some(C)).outcome, Outcome::Undecidable);
}

#[test]
fn a_baseline_needs_who_may_change_the_rules() {
    let mut world = World::new();
    // Sam and kim are not of the group, nor is the work's own key: together with ada, still one person.
    let stated = world.by("runner", baseline(MAIN, C, None));
    world.by("ada", agree(stated));
    let refused = world.by("sam", agree(stated));
    let verifier = Verifier::new(&world.log);
    assert!(verifier.problems().iter().any(|p| p.event == Some(refused) && p.text.contains("may not approve")));
    assert_eq!(verifier.reference(MAIN, Some(C)).outcome, Outcome::Invalid);
    world.by("lin", agree(stated));
    assert_eq!(Verifier::new(&world.log).reference(MAIN, Some(C)).outcome, Outcome::Valid);
    // A compromised key's word is taken back.
    let key = world.lin.key_id().to_string();
    world.by("ada", Payload::KeyRevoked { key, reason: Revocation::Compromised, from: None });
    assert_eq!(Verifier::new(&world.log).reference(MAIN, Some(C)).outcome, Outcome::Invalid);

    for (reference, at) in [("refs/plektaro/log", C), ("main", C), ("refs/heads/a b", C), (MAIN, "git:12")] {
        let mut world = World::new();
        let wrong = world.by("ada", baseline(reference, at, None));
        let verifier = Verifier::new(&world.log);
        assert!(verifier.problems().iter().any(|p| p.event == Some(wrong)), "{reference} {at}");
    }
}

#[test]
fn a_deployment_rests_on_an_unbroken_chain_or_a_baseline() {
    let tag = "refs/tags/v1.2.0";
    // Smuggled: the tag stood at D by the log, and is moved from E.
    let mut world = World::new();
    world.review("lin", D, Verdict::Approve);
    world.review("lin", C, Verdict::Approve);
    world.by("runner", move_of(tag, None, Some(D)));
    let moved = world.by("runner", move_of(tag, Some(E), Some(C)));
    let request = world.request();
    world.approve("kim", request);
    let deploy = |world: &World| Verifier::new(&world.log).deploy(&request, world.now + 1_000);
    let refused = deploy(&world);
    assert!(refused.outcome == Outcome::Invalid && refused.reasons[0].contains("after a gap"), "{:?}", refused.reasons);
    assert!(Verifier::new(&world.log).deployable("production", C).is_err());
    // A baseline puts it there – the approvals are needed as before.
    let stated = world.by("ada", baseline(tag, C, Some(moved)));
    world.by("lin", agree(stated));
    let allowed = deploy(&world);
    assert_eq!(allowed.outcome, Outcome::Valid, "{:?}", allowed.reasons);
    assert!(allowed.reasons[1].contains("comes from the baseline"), "{:?}", allowed.reasons);
    assert!(Verifier::new(&world.log).rests_on_baseline(&request));
}

#[test]
fn a_branch_may_come_and_go() {
    let mut world = World::new();
    let topic = "refs/heads/topic";
    world.by("runner", move_of(topic, None, Some(C)));
    world.by("runner", move_of(topic, Some(C), None));
    world.by("runner", move_of(topic, None, Some(D)));
    world.by("runner", move_of(topic, Some(D), Some(E)));
    let verifier = Verifier::new(&world.log);
    assert_eq!(verifier.log().outcome, Outcome::Valid, "{:?}", verifier.log().reasons);
    assert_eq!(verifier.reference(topic, Some(E)).outcome, Outcome::Valid);
    assert_eq!(verifier.way(topic, None, Some(E)).map(|w| w.len()), Some(2));
    assert!(verifier.way(topic, Some("git:0"), Some(E)).is_none() && verifier.way(topic, None, Some(D)).is_none());
    // Two moves from the same place still contradict each other.
    world.by("runner", move_of(topic, Some(D), Some(C)));
    let verifier = Verifier::new(&world.log);
    assert!(verifier.problems().iter().any(|p| p.text.contains("diverges")));
}

#[test]
fn a_signature_that_held_is_remembered_for_the_same_bytes_only() {
    let mut world = World::new();
    world.review("ada", C, Verdict::Approve);
    let read = |files: &[(String, Vec<u8>)]| {
        let mut log = WorkLog::new();
        for (_, content) in files {
            log.insert(content).unwrap();
        }
        log
    };
    let files: Vec<(String, Vec<u8>)> = world.log.files().collect();
    let log = read(&files);
    assert_eq!(log.checked().count(), 0);
    assert_eq!(Verifier::new(&log).log().outcome, Outcome::Valid);
    let checked: std::collections::HashSet<_> = log.checked().collect();
    assert_eq!(checked.len(), log.len());
    assert_eq!(log.clone().checked().count(), log.len(), "a copy of the log knows it too");

    // The same event with another signature: what held before says nothing about it.
    let mut forged = files.clone();
    let last = forged.last_mut().unwrap();
    let mut record: serde_json::Value = serde_json::from_slice(&last.1).unwrap();
    let signature = record["sig"].as_str().unwrap();
    let first = if signature.starts_with('A') { "B" } else { "A" };
    record["sig"] = format!("{first}{}", &signature[1..]).into();
    last.1 = serde_json::to_vec(&record).unwrap();
    let forged = read(&forged);
    forged.trust(&checked);
    assert_eq!(forged.checked().count(), log.len() - 1);
    assert_eq!(Verifier::new(&forged).log().outcome, Outcome::Invalid);
    assert_eq!(forged.checked().count(), log.len() - 1, "a signature that does not hold is not remembered");
}

#[test]
fn a_request_names_the_files_it_is_handed() {
    let mut world = World::new();
    world.tag("sam", C);
    let built = Built { job: "build".into(), name: "app.tar.gz".into(), sha256: "ab".repeat(32) };
    let request = |results: &[Built]| Payload::DeploymentRequest {
        environment: "production".into(),
        commit: C.into(),
        run: None,
        by: None,
        results: results.to_vec(),
    };
    let with = world.by("runner", request(std::slice::from_ref(&built)));
    assert_eq!(Verifier::new(&world.log).deployment(&with).unwrap().results, [built]);
    // Without any, the event is as it was before there were results.
    let without = serde_json::to_value(request(&[])).unwrap();
    assert!(without.get("results").is_none(), "{without}");
}
