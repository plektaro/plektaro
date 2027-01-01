// SPDX-License-Identifier: MIT
//! Events with a false time (RFC 0001, 10): one dated far ahead must not take the others along.

use crate::{
    events::{Payload, Revocation, Verdict},
    log::{AHEAD_MS, Device, WorkLog},
    tests::*,
    verify::{Outcome, Verifier},
};
use kernoid_core::log::EventHash;

const DAY: u64 = 24 * HOUR;
/// The last time an event can have.
const LAST: u64 = (1 << 53) - 1;

/// A work with a release that may be deployed, and a review that sam – who may approve nothing – dated `at`.
fn with_a_false_time(at: u64) -> World {
    let mut world = World::new();
    world.now += DAY;
    world.review("ada", C, Verdict::Approve);
    world.tag("sam", C);
    let review = Payload::Review { proposal: None, head: D.into(), verdict: Verdict::Comment, text: None };
    world.sam.write_at(&mut world.log, at, &review).unwrap();
    world
}

/// An approval by kim's key, as a program of one's own writes it: at `at`, whatever the log says.
fn approve_at(world: &mut World, request: EventHash, at: u64) {
    let payload = Payload::Approval { request: request.to_string(), expires: None };
    Device::from_seed([4; 32]).write_at(&mut world.log, at, &payload).unwrap();
}

#[test]
fn what_is_signed_after_an_event_dated_far_ahead_has_the_true_time() {
    for at in [2 * DAY, 400 * DAY, LAST] {
        let mut world = with_a_false_time(at);
        for _ in 0..3 {
            world.now += HOUR;
            let request = world.request();
            let approval = world.approve("kim", request);
            let verifier = Verifier::new(&world.log);
            let answer = verifier.deploy(&request, world.now);
            assert_eq!(answer.outcome, Outcome::Valid, "{at}: {:?}", answer.reasons);
            assert_eq!(world.log.get(&approval).unwrap().event().time.wall_ms, world.now);
            assert!(verifier.log().outcome == Outcome::Valid, "{:?}", verifier.log().reasons);
        }
        assert_eq!(world.log.ahead(world.now).len(), 1);
        // Another copy, which got the events in another order, says the same.
        let mut copy = WorkLog::new();
        for (_, content) in world.log.files() {
            copy.insert(&content).unwrap();
        }
        assert_eq!(Verifier::new(&copy).problems(), Verifier::new(&world.log).problems());
        assert_eq!(Verifier::new(&copy).moves().len(), Verifier::new(&world.log).moves().len());
    }
}

#[test]
fn a_revocation_or_leaving_holds_though_an_event_is_dated_far_ahead() {
    for over in ["lost", "left"] {
        let mut world = with_a_false_time(400 * DAY);
        world.now += HOUR;
        let over = match over {
            "lost" => {
                let key = world.kim.key_id().to_string();
                Payload::KeyRevoked { key, reason: Revocation::Lost, from: None }
            }
            _ => Payload::PersonLeft { handle: "kim".into() },
        };
        world.by("ada", over);
        world.now += HOUR;
        let request = world.request();
        let now = world.now;
        approve_at(&mut world, request, now);
        let verifier = Verifier::new(&world.log);
        assert_eq!(verifier.deploy(&request, now).outcome, Outcome::Invalid);
        assert_eq!(verifier.problems().len(), 1, "{:?}", verifier.problems());
        // Who would take it can know, even if it claims to be older.
        assert!(verifier.over(&world.kim.key_id()).is_some() && verifier.over(&world.sam.key_id()).is_none());
    }
}

#[test]
fn a_clock_goes_along_only_as_far_as_clocks_may_be_off() {
    let mut world = with_a_false_time(DAY);
    let near = world.now + AHEAD_MS;
    let review = Payload::Review { proposal: None, head: D.into(), verdict: Verdict::Comment, text: None };
    world.sam.write_at(&mut world.log, near, &review).unwrap();
    assert!(world.log.ahead(world.now).is_empty());
    let after = world.ada.write(&mut world.log, world.now, &review).unwrap();
    assert_eq!(world.log.get(&after).unwrap().event().time.wall_ms, near, "after what it may have seen");
    // The clock of one four minutes ahead, that of another four behind: the server takes both, and the second follows the first.
    let (fast, slow) = (near, near - 8 * 60_000);
    let second = world.ada.write(&mut world.log, slow, &review).unwrap();
    assert_eq!(world.log.get(&second).unwrap().event().time.wall_ms, fast);
    // A device that dated something far ahead itself goes on with its chain, at the true time.
    world.sam.write_at(&mut world.log, 400 * DAY, &review).unwrap();
    let back = Device::from_seed([3; 32]).write(&mut world.log, world.now, &review).unwrap();
    assert_eq!(world.log.get(&back).unwrap().event().time.wall_ms, near);
    assert!(Verifier::new(&world.log).problems().is_empty());
}
