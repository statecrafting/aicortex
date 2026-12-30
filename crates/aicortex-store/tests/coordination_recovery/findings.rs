//! Which findings stand, who sees them, and what an erasure leaves of them (spec 045
//! B-7, B-11, D-40).

use aicortex_store::coordination_findings::{Verdict, Weighed, standing, verdict};
use aicortex_store::{
    Action, Asked, CoordinationEraser, CoordinationFindings, CoordinationReader,
    CoordinationReports, Denial, Known, Occurrence, Read, Reported, ScopeId, Sender,
};
use aicortex_types::coordination_finding::{Aspect, Finding, UNKNOWN};
use aicortex_types::{RequestId, Scope};
use rahi_store::{StoreHandle, Value};
use serde_json::json;

use super::{
    common::{Fixture, three_nodes},
    coordination_support::*,
};

pub const HEAD: &str = "cf2907b633ab7b09b345c734e2678b1c36faf355";
const NEXT: &str = "17ad18b3d4beb52f81b5f5252741ea0a6aa98ccb";

pub fn found(aspect: Aspect, value: &str, commit: Option<&str>) -> Finding {
    let mut finding = json!({
        "subject": { "host": "github.com", "repository": "R_1", "object": "item", "id": "7" },
        "aspect": aspect.label(),
        "value": value,
    });
    if let Some(commit) = commit {
        *finding.pointer_mut("/subject/object").unwrap() = json!("spec");
        let all = finding.as_object_mut().unwrap();
        all.insert("commit".to_owned(), json!(commit));
    }
    serde_json::from_value(finding).unwrap()
}

pub fn pull(value: &str) -> Finding {
    found(Aspect::PullRequest, value, None)
}

/// An observation by somebody at a time, about a request or about none.
pub fn seen(scope: &Scope, (by, id): (&str, &str), at: u64, about: Option<&str>) -> Sent {
    let any = Asked::Act(Action::Report);
    let mut sent = Sent::new(scope, (by, id), ("work-reported", "p", None), any);
    let mut event = serde_json::to_value(&sent.event).unwrap();
    *event.pointer_mut("/type").unwrap() = json!("aicortex.coordination.source-observed.v1");
    let data = event.pointer_mut("/data").unwrap().as_object_mut().unwrap();
    data.insert("kind".to_owned(), json!("source-observed"));
    data.insert("observedAt".to_owned(), json!(at));
    let evidence = json!([{ "kind": "uncommitted", "checkout": "run-1",
        "repository": "https://github.com/statecrafting/rahi" }]);
    data.insert("evidence".to_owned(), evidence);
    data.remove("request");
    if let Some(request) = about {
        let about = json!({ "id": request, "revision": 1 });
        data.insert("request".to_owned(), about);
    }
    sent.original = serde_json::to_vec(&json!({ "event": event })).unwrap();
    sent.event = serde_json::from_value(event).unwrap();
    sent
}

pub async fn send(
    store: &StoreHandle,
    scope: &Scope,
    by: &str,
    sent: &Sent,
    findings: &[Finding],
) -> Read<Reported> {
    let occurrence = Occurrence {
        event: &sent.event,
        findings,
        original: &sent.original,
    };
    CoordinationReports::record(store, scope, &sender(by), occurrence, NOW)
        .await
        .unwrap()
}

pub async fn keep(store: &StoreHandle, scope: &Scope, by: &str, sent: &Sent, one: Finding) -> u64 {
    match send(store, scope, by, sent, &[one]).await {
        Read::Found(reported) => reported.seq,
        other => panic!("not kept: {other:?}"),
    }
}

pub async fn known(store: &StoreHandle, scope: &Scope, by: &Sender) -> Vec<Known> {
    match CoordinationFindings::known(store, scope, by, false, 0, 100).await {
        Ok(Read::Found(known)) => known,
        other => panic!("not read: {other:?}"),
    }
}

/// The values that stand about the one thing that is known.
pub async fn values(store: &StoreHandle, scope: &Scope, by: &str) -> Vec<String> {
    let all = known(store, scope, &sender(by)).await;
    assert!(all.len() <= 1, "more than one thing: {all:?}");
    let findings = all.iter().flat_map(|one| &one.findings);
    findings
        .map(|one| one.finding.parts().value.clone())
        .collect()
}

fn weighed(aspect: Aspect, value: &str, observed: i64, admitted: bool) -> Weighed {
    Weighed {
        aspect,
        value: value.to_owned(),
        observed,
        admitted,
    }
}

/// The whole rule, a line for each case.
#[test]
fn the_rule_between_two_findings() {
    use Verdict::{Both, Earlier, Later};
    let (pr, spec) = (Aspect::PullRequest, Aspect::SpecStatus);
    for (aspect, there, comes, expected) in [
        // What can change: the one seen last, in whatever order they came.
        (pr, ("open", 1, false), ("merged", 2, false), Later),
        (pr, ("merged", 2, false), ("open", 1, false), Earlier),
        (pr, ("open", 1, false), ("merged", 1, false), Both),
        // Nobody replaces what was checked by what was not.
        (pr, ("open", 1, true), ("merged", 2, false), Both),
        (pr, ("open", 1, true), ("merged", 2, true), Later),
        (pr, ("merged", 2, false), ("open", 1, true), Both),
        // What a commit fixes has one value, whenever it was seen.
        (spec, ("draft", 1, false), ("approved", 2, false), Both),
        (spec, ("draft", 1, true), ("approved", 2, true), Both),
        // The same said again: the checked one, else the last.
        (pr, ("open", 1, true), ("open", 2, false), Earlier),
        (pr, ("open", 2, false), ("open", 1, true), Later),
        (pr, ("open", 1, false), ("open", 2, false), Later),
        // Unknown is news of what can change, and of nothing else.
        (pr, ("open", 1, true), (UNKNOWN, 2, false), Later),
        (pr, ("open", 1, false), (UNKNOWN, 1, false), Earlier),
        (pr, (UNKNOWN, 1, false), ("open", 1, false), Later),
        (spec, ("draft", 1, false), (UNKNOWN, 2, false), Earlier),
        (spec, (UNKNOWN, 2, false), ("draft", 1, false), Later),
    ] {
        let there = weighed(aspect, there.0, there.1, there.2);
        let comes = weighed(aspect, comes.0, comes.1, comes.2);
        assert_eq!(verdict(&there, &comes), expected, "{there:?} {comes:?}");
    }
    let all = [
        weighed(spec, "draft", 1, false),
        weighed(spec, "approved", 2, false),
        weighed(spec, "draft", 3, false),
    ];
    assert_eq!(standing(&all).into_iter().collect::<Vec<_>>(), [1, 2]);
    assert!(standing(&[]).is_empty());
}

/// C09, C10: what was seen last stands, also when it came first; a spec and another
/// commit are things of their own; two values of one commit are a conflict.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c09_c10_what_was_seen_last_stands() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let one = |id: &'static str, at| seen(&scope, ("r", id), at, None);
    keep(&store, &scope, "r", &one("1", 20), pull("merged")).await;
    keep(&store, &scope, "r", &one("2", 10), pull("open")).await;
    assert_eq!(values(&store, &scope, "r").await, ["merged"]);
    keep(&store, &scope, "r", &one("3", 30), pull(UNKNOWN)).await;
    assert_eq!(values(&store, &scope, "r").await, [UNKNOWN]);

    for (id, value, commit) in [
        ("4", "draft", HEAD),
        ("5", "approved", NEXT),
        ("6", "approved", HEAD),
    ] {
        let finding = found(Aspect::SpecStatus, value, Some(commit));
        keep(&store, &scope, "r", &one(id, 40), finding).await;
    }
    let all = known(&store, &scope, &sender("r")).await;
    let conflicts: Vec<_> = all.iter().map(Known::is_conflict).collect();
    assert_eq!(conflicts.len(), 3);
    assert_eq!(conflicts.iter().filter(|one| **one).count(), 1);
    node.shutdown().await;
}

/// C17: the same observation by two transports is one that stands, and a repeat of the
/// same bytes writes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c17_one_observation_by_two_ways_stands_once() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let poll = seen(&scope, ("r", "poll"), 10, None);
    keep(&store, &scope, "r", &poll, pull("merged")).await;
    keep(&store, &scope, "r", &poll, pull("merged")).await;
    assert_eq!(count(&store, "coordination_finding").await, 1);
    let hook = seen(&scope, ("r2", "hook"), 10, None);
    let last = keep(&store, &scope, "r2", &hook, pull("merged")).await;
    assert_eq!(count(&store, "coordination_finding").await, 2);
    let all = known(&store, &scope, &sender("r")).await;
    let standing: Vec<_> = all.iter().flat_map(|one| &one.findings).collect();
    let reports: Vec<_> = standing.iter().map(|one| one.report).collect();
    assert_eq!(reports, [last]);
    node.shutdown().await;
}

/// Any sender's later finding takes the place of what can change. Both name who said
/// them, and the earlier one can still be read, by who may see it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_another_sender_replaced_is_still_shown() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let first = seen(&scope, ("r", "1"), 10, None);
    keep(&store, &scope, "r", &first, pull("open")).await;
    let second = seen(&scope, ("a", "2"), 20, None);
    keep(&store, &scope, "a", &second, pull("merged")).await;
    assert_eq!(values(&store, &scope, "r").await, ["merged"]);
    // It is told that another had said the one before, unless it does not see that one.
    for (by, another) in [("r", true), ("a", false)] {
        let all = known(&store, &scope, &sender(by)).await;
        let one = all.first().unwrap().findings.first().unwrap();
        assert_eq!(one.follows_another, another, "{by}");
    }
    let mut histories = Vec::new();
    for by in ["r", "a"] {
        let like = pull(UNKNOWN);
        let read = CoordinationFindings::history(&store, &scope, &sender(by), &like, 0, 100).await;
        let Ok(Read::Found(all)) = read else {
            panic!("not read");
        };
        let all = all.iter().map(|one| {
            let value = one.finding.parts().value.clone();
            (one.by.as_str().to_owned(), value, one.stands)
        });
        histories.push(all.collect::<Vec<_>>());
    }
    let later = ("a".to_owned(), "merged".to_owned(), true);
    let earlier = ("r".to_owned(), "open".to_owned(), false);
    assert_eq!(histories, [vec![later.clone(), earlier], vec![later]]);
    node.shutdown().await;
}

/// A time that has not come is read as now, so nobody holds a place for later.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_finding_is_not_seen_in_the_future() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let ahead = seen(&scope, ("r", "1"), 9_000_000_000, None);
    keep(&store, &scope, "r", &ahead, pull("open")).await;
    let all = known(&store, &scope, &sender("r")).await;
    let observed: Vec<_> = all.iter().flat_map(|one| &one.findings).collect();
    assert_eq!(observed.first().unwrap().observed, NOW);
    node.shutdown().await;
}

/// A finding that points at no evidence, one thing said twice, and too many are
/// refused, and nothing of the report is kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_report_with_a_wrong_finding_is_not_kept() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let mut nowhere = serde_json::to_value(pull("open")).unwrap();
    let all = nowhere.as_object_mut().unwrap();
    all.insert("evidence".to_owned(), json!([4]));
    let nowhere = serde_json::from_value(nowhere).unwrap();
    let contradiction = Denial::Contradiction { field: "findings" };
    let limit = Denial::Limit {
        what: "findings in a report",
        most: 64,
    };
    for (findings, expected) in [
        (vec![nowhere], &contradiction),
        (vec![pull("open"), pull("merged")], &contradiction),
        (vec![pull("open"); 65], &limit),
    ] {
        let sent = seen(&scope, ("r", "1"), 10, None);
        let answer = send(&store, &scope, "r", &sent, &findings).await;
        assert!(matches!(&answer, Read::Refused(denial) if denial == expected));
        assert_eq!(count(&store, "coordination_event").await, 0);
        assert_eq!(count(&store, "coordination_finding").await, 0);
    }
    node.shutdown().await;
}

/// C13: a recipient sees its own findings and those of a request it sees; who has no
/// grant sees none.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c13_a_finding_is_shown_to_who_sees_its_request() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let sent = seen(&scope, ("r", "1"), 10, None);
    keep(&store, &scope, "r", &sent, pull("open")).await;
    assert!(known(&store, &scope, &sender("a")).await.is_empty());
    let own = seen(&scope, ("a", "2"), 10, None);
    keep(&store, &scope, "a", &own, pull("merged")).await;
    assert_eq!(values(&store, &scope, "a").await, ["merged"]);
    assert_eq!(values(&store, &scope, "r").await, ["open", "merged"]);
    let stranger =
        CoordinationFindings::known(&store, &scope, &sender("nobody"), false, 0, 100).await;
    assert!(matches!(stranger, Ok(Read::Refused(Denial::NoGrant))));
    node.shutdown().await;
}

/// The finding stands when its report is gone, and says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_finding_outlives_its_report() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let sent = seen(&scope, ("r", "1"), 10, None);
    keep(&store, &scope, "r", &sent, pull("open")).await;
    let before = known(&store, &scope, &sender("r")).await;
    run(
        &store,
        "DELETE FROM coordination_event WHERE scope_id = ?1",
        vec![Value::from(&ScopeId::of(&scope))],
    )
    .await;
    let after = known(&store, &scope, &sender("r")).await;
    let removed = |all: &[Known]| -> Vec<bool> {
        let findings = all.iter().flat_map(|one| &one.findings);
        findings.map(|one| one.report_removed).collect()
    };
    assert_eq!(
        (removed(&before), removed(&after)),
        (vec![false], vec![true])
    );
    node.shutdown().await;
}

/// C14, B-11: the findings of an erased request go with it, and what they had
/// replaced stands as if they had never come.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c14_an_erasure_takes_the_findings_of_its_request() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let create = Sent::create(&scope, "p", content(&[], "a fix"));
    recorded(&store, &scope, "asker", &create).await;
    let before = seen(&scope, ("r", "1"), 10, None);
    keep(&store, &scope, "r", &before, pull("open")).await;
    let about = seen(&scope, ("r", "2"), 20, Some("p"));
    keep(&store, &scope, "r", &about, pull("merged")).await;
    assert_eq!(values(&store, &scope, "r").await, ["merged"]);

    let request = RequestId::new("p").unwrap();
    CoordinationEraser::erase(&store, &scope, &sender(scope.owner.as_str()), &request, NOW)
        .await
        .unwrap();
    assert_eq!(count(&store, "coordination_finding").await, 1);
    assert_eq!(values(&store, &scope, "r").await, ["open"]);
    node.shutdown().await;
}

/// Record a finding about request `p` and one about none, and return the two reports.
async fn two_findings(store: &StoreHandle, scope: &Scope) -> (u64, u64) {
    let create = Sent::create(scope, "p", content(&[], "a fix"));
    recorded(store, scope, "asker", &create).await;
    let about = seen(scope, ("r", "about"), 10, Some("p"));
    let about = keep(store, scope, "r", &about, pull("open")).await;
    let alone = seen(scope, ("r", "alone"), 10, None);
    let spec = found(Aspect::SpecStatus, "draft", Some(HEAD));
    (about, keep(store, scope, "r", &alone, spec).await)
}

/// B-11: the schema removes the findings of a request with the bytes of their reports,
/// and those of a scope with its head, whatever statement deletes these.
const DELETES: [&str; 2] = [
    "DELETE FROM coordination_object WHERE scope_id = ?1 AND object_id IN (
         SELECT original FROM coordination_event WHERE scope_id = ?1 AND request_id = 'p')",
    "DELETE FROM coordination_head WHERE scope_id = ?1",
];

/// The findings in the node's own copy, once it has `expected` of them.
pub async fn own_copy(store: &StoreHandle, expected: i64) {
    #[derive(serde::Deserialize)]
    struct Count {
        count: i64,
    }
    let mut last = -1;
    for _ in 0..200 {
        let sql = "SELECT COUNT(*) AS count FROM coordination_finding";
        // Not yet there is an error on a node that is behind.
        if let Ok(rows) = store.query::<Count>(sql, vec![]).await {
            last = rows.first().unwrap().count;
        }
        if last == expected {
            return;
        }
        tokio::time::sleep(core::time::Duration::from_millis(50)).await;
    }
    panic!("the node has {last} findings, not {expected}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_schema_removes_findings_on_every_node() {
    let nodes = three_nodes().await;
    let handles: Vec<_> = nodes.iter().map(|(store, _)| store.handle()).collect();
    let (store, scope) = (handles.first().unwrap(), scope("almanac"));
    store.migrate(aicortex_store::migrations()).await.unwrap();
    opened(store, &scope).await;
    two_findings(store, &scope).await;
    for handle in &handles {
        own_copy(handle, 2).await;
    }
    for (sql, left) in DELETES.into_iter().zip([1, 0]) {
        run(store, sql, vec![Value::from(&ScopeId::of(&scope))]).await;
        for handle in &handles {
            own_copy(handle, left).await;
        }
    }
    for (store, _) in &nodes {
        store.shutdown().await.unwrap();
    }
}

/// What removes the reports of a closed request leaves what they found.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_finding_stays_when_events_are_pruned() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let (about, _) = two_findings(&store, &scope).await;
    run(
        &store,
        "UPDATE coordination_request SET work = 'cancelled' WHERE scope_id = ?1",
        vec![Value::from(&ScopeId::of(&scope))],
    )
    .await;
    let later = rahi_types::UnixSeconds::new(NOW.get() + 1);
    let pruned = CoordinationReader::prune(&store, &scope, later).await;
    assert_eq!(pruned.unwrap(), 2);
    let all = known(&store, &scope, &sender("r")).await;
    let all: Vec<_> = all.iter().flat_map(|one| &one.findings).collect();
    assert_eq!(all.len(), 2);
    let gone = all.iter().find(|one| one.report == about).unwrap();
    assert!(gone.report_removed);
    node.shutdown().await;
}
