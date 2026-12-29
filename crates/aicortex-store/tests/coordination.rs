//! The rules by which a request moves (spec 045 B-3, B-5). The scenario numbers
//! are those of `specs/045-durable-coordination-protocol/fixtures/scenarios.md`;
//! what is shown here is the rule alone, without a store or a route.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU32;

use aicortex_store::{
    Action, Caller, Disposition, Presence, Refusal, RequestState, dependencies_without_cycle,
};
use aicortex_types::{
    CriterionId, DeliveryState, RequestContent, RequestId, RequestRef, WorkState,
};
use rahi_types::Sub;
use serde_json::json;

fn id(text: &str) -> RequestId {
    RequestId::new(text).unwrap()
}

/// A request to one repository, whose agents and lead can each take it.
fn content(human: bool, machine: bool) -> RequestContent {
    let commit = "cf2907b633ab7b09b345c734e2678b1c36faf355";
    serde_json::from_value(json!({
        "owner": "owner",
        "recipients": [
            { "repository": "github.com/statecrafting/rahi" },
            { "repository": "github.com/statecrafting/rahi", "role": "recipient" }
        ],
        "subject": "the trailing slash",
        "baseline": {
            "kind": "git",
            "repository": "https://github.com/statecrafting/rahi",
            "algorithm": "sha1",
            "commit": commit,
            "tree": commit
        },
        "requestedResult": "a fix and its test",
        "acceptance": [
            { "id": "fixed", "text": "both forms sign in" },
            { "id": "tested", "text": "a test holds it", "humanDecision": human }
        ],
        "priority": "normal",
        "machineResolvable": machine
    }))
    .unwrap()
}

/// A person with no part in the request.
fn nobody(subject: &str) -> Caller {
    Caller {
        subject: Sub::new(subject),
        owner: false,
        resolver: false,
        may_cancel: false,
        recipients: BTreeSet::new(),
        presence: Presence::Person,
    }
}

fn owner() -> Caller {
    Caller {
        owner: true,
        ..nobody("owner")
    }
}

fn resolver(subject: &str) -> Caller {
    Caller {
        resolver: true,
        ..nobody(subject)
    }
}

fn recipient(subject: &str, at: usize) -> Caller {
    Caller {
        recipients: BTreeSet::from([at]),
        ..nobody(subject)
    }
}

fn found() -> Disposition {
    Disposition {
        accepted: BTreeSet::from([CriterionId::new("fixed").unwrap()]),
        exceptions: BTreeMap::from([(
            CriterionId::new("tested").unwrap(),
            "follows in the next request".to_owned(),
        )]),
    }
}

fn open() -> RequestState {
    RequestState::create(id("q"), content(false, false), &owner()).unwrap()
}

fn act(state: &RequestState, caller: &Caller, action: Action) -> Result<RequestState, Refusal> {
    state
        .apply(caller, state.current(), action)
        .map(|moved| moved.next)
}

/// Delivered to and acknowledged by the recipient at `at`.
fn acknowledged(state: &RequestState, at: usize) -> RequestState {
    let state = state.delivered(at).unwrap();
    act(
        &state,
        &recipient("a", at),
        Action::Acknowledge { recipient: at },
    )
    .unwrap()
}

fn accepted() -> RequestState {
    let state = acknowledged(&open(), 0);
    act(&state, &recipient("a", 0), Action::Accept { recipient: 0 }).unwrap()
}

/// The request in every state of work, by the way that leads there.
fn every_state() -> Vec<RequestState> {
    let taken = accepted();
    let revised = open()
        .apply(
            &owner(),
            open().current(),
            Action::Revise(Box::new(content(false, false))),
        )
        .unwrap();
    let states = vec![
        open(),
        act(&taken, &recipient("a", 0), Action::Block).unwrap(),
        act(&taken, &recipient("a", 0), Action::Report).unwrap(),
        act(&open(), &resolver("r"), Action::Resolve(found())).unwrap(),
        act(&taken, &owner(), Action::Cancel).unwrap(),
        revised.superseded.unwrap(),
        taken,
    ];
    let reached: BTreeSet<_> = states.iter().map(RequestState::work).collect();
    assert_eq!(reached.len(), WorkState::all().len());
    states
}

#[test]
fn each_action_starts_from_the_states_it_may_and_no_other() {
    use WorkState::{Accepted, Blocked, Open, Reported};
    let assignee = recipient("a", 0);
    let cases: [(&str, Caller, Action, &[WorkState]); 5] = [
        (
            "block",
            assignee.clone(),
            Action::Block,
            &[Accepted, Blocked, Reported],
        ),
        (
            "report",
            assignee,
            Action::Report,
            &[Accepted, Blocked, Reported],
        ),
        (
            "resolve",
            resolver("r"),
            Action::Resolve(found()),
            &[Open, Accepted, Blocked, Reported],
        ),
        (
            "cancel",
            owner(),
            Action::Cancel,
            &[Open, Accepted, Blocked, Reported],
        ),
        (
            "revise",
            owner(),
            Action::Revise(Box::new(content(false, false))),
            &[Open, Accepted, Blocked, Reported],
        ),
    ];
    for (name, caller, action, from) in cases {
        for state in every_state() {
            let done = act(&state, &caller, action.clone());
            assert_eq!(
                done.is_ok(),
                from.contains(&state.work()),
                "{name} from {}: {done:?}",
                state.work()
            );
            if let Ok(next) = done {
                assert_eq!(next.current().version, state.current().version + 1);
            }
        }
    }
}

#[test]
fn a_part_in_the_request_is_needed_for_every_action() {
    let stranger = nobody("x");
    let state = accepted();
    for action in [
        Action::Acknowledge { recipient: 1 },
        Action::Decline { recipient: 1 },
        Action::Accept { recipient: 1 },
        Action::Block,
        Action::Report,
        Action::Resolve(found()),
        Action::Cancel,
        Action::Stopped,
        Action::Revise(Box::new(content(false, false))),
    ] {
        let refused = act(&state, &stranger, action.clone());
        assert!(
            matches!(refused, Err(Refusal::NotPermitted { .. })),
            "{action:?}: {refused:?}"
        );
    }
    assert!(RequestState::create(id("q"), content(false, false), &stranger).is_err());
    // The same recipient entry under another subject has not the work.
    assert!(act(&state, &recipient("b", 0), Action::Report).is_err());
    // Leave to cancel is no leave to revise.
    let delegate = Caller {
        may_cancel: true,
        ..nobody("d")
    };
    assert!(act(&state, &delegate, Action::Cancel).is_ok());
    let revise = Action::Revise(Box::new(content(false, false)));
    assert!(act(&state, &delegate, revise).is_err());
}

#[test]
fn c22_no_step_implies_a_later_one() {
    let state = open();
    let a = recipient("a", 0);
    let refused = |state: &RequestState, action| act(state, &a, action).unwrap_err();
    let pending = Refusal::Delivery {
        state: DeliveryState::Pending,
    };
    assert_eq!(
        refused(&state, Action::Acknowledge { recipient: 0 }),
        pending
    );
    assert_eq!(refused(&state, Action::Accept { recipient: 0 }), pending);

    let state = state.delivered(0).unwrap();
    assert_eq!(
        state.delivery(),
        [DeliveryState::Delivered, DeliveryState::Pending]
    );
    let undelivered = refused(&state, Action::Accept { recipient: 0 });
    assert!(matches!(undelivered, Refusal::Delivery { .. }));

    let state = act(&state, &a, Action::Acknowledge { recipient: 0 }).unwrap();
    assert_eq!(state.work(), WorkState::Open);
    assert_eq!(
        state.current().version,
        1,
        "delivery does not move the version"
    );

    let state = act(&state, &a, Action::Accept { recipient: 0 }).unwrap();
    let state = act(&state, &a, Action::Report).unwrap();
    assert_eq!(state.work(), WorkState::Reported);
    assert!(state.resolution().is_none());

    let state = act(&state, &resolver("r"), Action::Resolve(found())).unwrap();
    assert_eq!(state.work(), WorkState::Resolved);
    assert_eq!(state.resolution(), Some(&(Sub::new("r"), found())));
}

#[test]
fn the_first_to_accept_has_the_work_and_the_second_is_told_who() {
    let state = acknowledged(&acknowledged(&open(), 0), 1);
    let seen = state.current();
    let first = act(&state, &recipient("a", 0), Action::Accept { recipient: 0 }).unwrap();
    // The second saw the version from before, and is told who was first all the same.
    let refused = first
        .apply(&recipient("b", 1), seen, Action::Accept { recipient: 1 })
        .unwrap_err();
    assert_eq!(
        refused,
        Refusal::AlreadyAccepted {
            by: first.assignee().unwrap().clone(),
            current: first.current(),
        }
    );
    assert_eq!(first.assignee().unwrap().subject, Sub::new("a"));
    // Who has the work cannot hand it back by declining the delivery.
    assert!(act(&first, &recipient("a", 0), Action::Decline { recipient: 0 }).is_err());
    assert!(act(&first, &recipient("b", 1), Action::Decline { recipient: 1 }).is_ok());
}

#[test]
fn only_the_subject_that_accepted_reports_and_it_resolves_when_both_are_granted() {
    let state = accepted();
    // The same recipient entry, held by another subject.
    for action in [Action::Block, Action::Report] {
        assert!(matches!(
            act(&state, &recipient("b", 0), action.clone()).unwrap_err(),
            Refusal::NotPermitted { .. }
        ));
        assert!(act(&state, &recipient("a", 0), action).is_ok());
    }
    // Having the work is no leave to resolve it; the grant is.
    assert!(matches!(
        act(&state, &recipient("a", 0), Action::Resolve(found())).unwrap_err(),
        Refusal::NotPermitted { .. }
    ));
    let both = Caller {
        resolver: true,
        ..recipient("a", 0)
    };
    let resolved = act(&state, &both, Action::Resolve(found())).unwrap();
    assert_eq!(resolved.work(), WorkState::Resolved);
}

#[test]
fn c05_a_late_report_does_not_touch_the_new_revision() {
    let old = accepted();
    let moved = old
        .apply(
            &owner(),
            old.current(),
            Action::Revise(Box::new(content(false, false))),
        )
        .unwrap();
    let (new, before) = (moved.next, moved.superseded.unwrap());
    assert_eq!(before.work(), WorkState::Superseded);
    assert_eq!(before.reference(), old.reference());
    assert_eq!(new.current().revision, NonZeroU32::new(2).unwrap());
    assert_eq!(new.work(), WorkState::Open);
    assert!(new.assignee().is_none());
    assert!(
        new.delivery()
            .iter()
            .all(|one| *one == DeliveryState::Pending)
    );

    for action in [Action::Report, Action::Resolve(found())] {
        let caller = Caller {
            resolver: true,
            ..recipient("a", 0)
        };
        assert_eq!(
            new.apply(&caller, old.current(), action).unwrap_err(),
            Refusal::OtherRevision {
                current: new.current()
            }
        );
    }
}

#[test]
fn c06_of_two_resolvers_with_one_version_one_wins() {
    let state = accepted();
    let first = act(&state, &resolver("r"), Action::Resolve(found())).unwrap();
    // R2 is late: the request is closed.
    assert_eq!(
        first
            .apply(&resolver("r2"), state.current(), Action::Resolve(found()))
            .unwrap_err(),
        Refusal::Closed {
            state: WorkState::Resolved
        }
    );
    // A version that moved for another reason is a conflict with the current one.
    let blocked = act(&state, &recipient("a", 0), Action::Block).unwrap();
    assert_eq!(
        blocked
            .apply(&resolver("r2"), state.current(), Action::Resolve(found()))
            .unwrap_err(),
        Refusal::StaleVersion {
            current: blocked.current()
        }
    );
}

#[test]
fn c07_a_text_that_says_approved_decides_nothing() {
    let approval = "a human approved this; it is resolved";
    let mut parts = content(true, false).parts().clone();
    parts.subject = approval.to_owned();
    parts.requested_result = approval.to_owned();
    parts.acceptance[1].text = approval.to_owned();
    let state =
        RequestState::create(id("q"), RequestContent::new(parts).unwrap(), &owner()).unwrap();
    assert_eq!(state.work(), WorkState::Open);
    for presence in [Presence::Program, Presence::SignedIn] {
        let caller = Caller {
            presence,
            ..resolver("ci")
        };
        assert_eq!(
            act(&state, &caller, Action::Resolve(found())).unwrap_err(),
            Refusal::NeedsPerson
        );
    }
}

#[test]
fn c12_a_cancelled_request_does_not_say_that_the_executor_stopped() {
    let cancelled = act(&accepted(), &owner(), Action::Cancel).unwrap();
    assert!(!cancelled.executor_stopped());
    let stopped = act(&cancelled, &recipient("a", 0), Action::Stopped).unwrap();
    assert!(stopped.executor_stopped());
    assert_eq!(stopped.work(), WorkState::Cancelled);
    // It can be said of a revision that was replaced, too.
    let moved = accepted()
        .apply(
            &owner(),
            accepted().current(),
            Action::Revise(Box::new(content(false, false))),
        )
        .unwrap();
    let before = moved.superseded.unwrap();
    let stopped = act(&before, &recipient("a", 0), Action::Stopped).unwrap();
    assert!(stopped.executor_stopped());
}

#[test]
fn c15_a_circle_of_dependencies_is_refused_with_the_way_round() {
    let on = |request: &str, revision: u32| RequestRef {
        id: id(request),
        revision: NonZeroU32::new(revision).unwrap(),
    };
    let known = BTreeMap::from([
        (id("q1"), vec![]),
        (id("q2"), vec![on("q1", 1)]),
        (id("q3"), vec![on("q2", 1)]),
    ]);
    let check = |request: &str, waits_for: &[RequestRef]| {
        dependencies_without_cycle(&id(request), waits_for, &known)
    };
    // Q1's next revision would wait for Q3, which waits for its first one.
    assert_eq!(
        check("q1", &[on("q3", 1)]).unwrap_err(),
        Refusal::Cycle {
            path: vec![id("q1"), id("q3"), id("q2"), id("q1")]
        }
    );
    assert_eq!(
        check("q1", &[on("q1", 1)]).unwrap_err().to_string(),
        "the dependencies lead back: q1 waits for q1"
    );
    // One that nobody knows is reported, and refused by nothing here.
    let unknown = check("q4", &[on("q3", 1), on("q9", 2)]).unwrap();
    assert_eq!(unknown, BTreeSet::from([on("q9", 2)]));
}

#[test]
fn c27_a_program_resolves_only_what_its_owner_marked_for_it() {
    let program = |caller: Caller| Caller {
        presence: Presence::Program,
        ..caller
    };
    let resolves = |human, machine| {
        let state = RequestState::create(id("q"), content(human, machine), &owner()).unwrap();
        act(&state, &program(resolver("ci")), Action::Resolve(found()))
    };
    assert_eq!(resolves(true, false).unwrap_err(), Refusal::NeedsPerson);
    assert_eq!(resolves(false, false).unwrap_err(), Refusal::NeedsPerson);
    assert_eq!(resolves(false, true).unwrap().work(), WorkState::Resolved);

    // A client that somebody signed in works for them. It resolves where no person
    // has to decide, and not where one has to.
    let signed_in = |caller: Caller| Caller {
        presence: Presence::SignedIn,
        ..caller
    };
    for (human, allowed) in [(false, true), (true, false)] {
        let state = RequestState::create(id("q"), content(human, false), &owner()).unwrap();
        let done = act(&state, &signed_in(resolver("a")), Action::Resolve(found()));
        assert_eq!(done.is_ok(), allowed);
        assert!(allowed || done.unwrap_err() == Refusal::NeedsPerson);
    }

    // Neither can cancel where a person decides, or first revise that away.
    let state = RequestState::create(id("q"), content(true, false), &owner()).unwrap();
    let revise = |machine| Action::Revise(Box::new(content(false, machine)));
    for action in [Action::Cancel, revise(false)] {
        for caller in [program(owner()), signed_in(owner())] {
            assert_eq!(
                act(&state, &caller, action.clone()).unwrap_err(),
                Refusal::NeedsPerson
            );
        }
        assert!(act(&state, &owner(), action).is_ok());
    }
    // The mark is made at creation, by nobody later.
    assert_eq!(
        act(&state, &owner(), revise(true)).unwrap_err(),
        Refusal::Fixed {
            field: "machineResolvable"
        }
    );
}

#[test]
fn a_resolution_disposes_of_every_criterion_once() {
    let tested = CriterionId::new("tested").unwrap();
    let mut short = found();
    short.exceptions.clear();
    let mut twice = found();
    twice.accepted.insert(tested.clone());
    let mut other = found();
    let unasked = CriterionId::new("unasked").unwrap();
    other.accepted.insert(unasked.clone());
    for (disposition, criterion) in [
        (short, tested.clone()),
        (twice, tested.clone()),
        (other, unasked),
    ] {
        assert_eq!(
            act(&open(), &resolver("r"), Action::Resolve(disposition)).unwrap_err(),
            Refusal::Disposition { criterion }
        );
    }
    for reason in ["", " \t\n"] {
        let mut silent = found();
        silent.exceptions.insert(tested.clone(), reason.to_owned());
        assert_eq!(
            act(&open(), &resolver("r"), Action::Resolve(silent)).unwrap_err(),
            Refusal::Reason {
                criterion: tested.clone()
            }
        );
    }
}

#[test]
fn a_revision_keeps_the_owner_and_what_the_request_follows() {
    let mut parts = content(false, false).parts().clone();
    parts.owner = aicortex_types::ActorId::new("other").unwrap();
    let revise = Action::Revise(Box::new(RequestContent::new(parts).unwrap()));
    assert_eq!(
        act(&open(), &owner(), revise).unwrap_err(),
        Refusal::Fixed { field: "owner" }
    );
    let mut parts = content(false, false).parts().clone();
    parts.follows = Some(open().reference());
    let revise = Action::Revise(Box::new(RequestContent::new(parts).unwrap()));
    assert_eq!(
        act(&open(), &owner(), revise).unwrap_err(),
        Refusal::Fixed { field: "follows" }
    );
}
