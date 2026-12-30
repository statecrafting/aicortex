//! Making room for reports: what goes, what stays, and who may (spec 045 B-11, D-50).

use aicortex_store::{
    CoordinationReports, Denial, MAX_REMOVED, MAX_REPORTS, Occurrence, Presence, Read, Refusal,
    ReportCount, Room, ScopeId, Sender,
};
use aicortex_types::Scope;
use aicortex_types::coordination_finding::Aspect;
use rahi_store::{StoreHandle, Value};
use rahi_types::UnixSeconds;

use super::{
    common::{Fixture, three_nodes},
    coordination_support::*,
    findings::{found, keep, known, own_copy, pull, seen, send},
    reports::{flood, kept, report},
    settling::{conflict, decision, settle},
};

const LATER: UnixSeconds = UnixSeconds::new(NOW.get() + 1);

async fn make(store: &StoreHandle, scope: &Scope, before: UnixSeconds) -> (u64, bool) {
    let owner = sender(scope.owner.as_str());
    let done = CoordinationReports::make_room(store, scope, &owner, before, LATER).await;
    match done.unwrap() {
        Room::Made { removed, more } => (removed, more),
        Room::Refused(denial) => panic!("refused: {denial:?}"),
    }
}

async fn counted(store: &StoreHandle, scope: &Scope) -> ReportCount {
    let id = ScopeId::of(scope);
    CoordinationReports::count(store, id.as_str())
        .await
        .unwrap()
}

/// How many Decisions of a removal wait for the chain, with what they say.
async fn decisions(store: &StoreHandle) -> Vec<String> {
    #[derive(serde::Deserialize)]
    struct Row {
        payload: String,
    }
    let sql = "SELECT CAST(decision AS TEXT) AS payload FROM decision_outbox
               WHERE CAST(decision AS TEXT) LIKE '%coordination.room%' ORDER BY 1";
    let rows: Vec<Row> = store.query_consistent(sql, vec![]).await.unwrap();
    rows.into_iter().map(|row| row.payload).collect()
}

/// The oldest go first, 1,000 in a call, and a full scope takes a report again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_full_scope_takes_reports_again() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let create = Sent::create(&scope, "p", content(&[], "a fix"));
    recorded(&store, &scope, "asker", &create).await;
    flood(&store, &scope, MAX_REPORTS, true).await;
    let next = report(&scope, ("b", "next"), "source-observed", None);
    assert!(matches!(
        send(&store, &scope, "b", &next, &[]).await,
        Read::Refused(Denial::Limit { .. })
    ));

    // The flood was recorded at 5.
    assert_eq!(make(&store, &scope, UnixSeconds::new(5)).await, (0, false));
    assert!(decisions(&store).await.is_empty());
    let begun = std::time::Instant::now();
    let most = u64::from(MAX_REMOVED);
    assert_eq!(make(&store, &scope, NOW).await, (most, true));
    println!(
        "{MAX_REMOVED} of {MAX_REPORTS} removed in {:?}",
        begun.elapsed()
    );
    let told = decisions(&store).await;
    assert_eq!(told.len(), 1);
    let told = told.first().unwrap();
    assert!(told.contains("coordination_room") && told.contains("1000"));
    assert!(!told.contains("urn:test:flood"));

    kept(&store, &scope, "b", &next).await;
    let lines = u64::from(MAX_REPORTS);
    let kept = lines - most + 1;
    let lines = lines + 1;
    assert_eq!(counted(&store, &scope).await, ReportCount { kept, lines });
    // The one that was just kept is not older than NOW.
    for left in (0..9).rev() {
        assert_eq!(make(&store, &scope, NOW).await, (most, left > 0));
    }
    assert_eq!(
        counted(&store, &scope).await,
        ReportCount { kept: 1, lines }
    );
    node.shutdown().await;
}

/// What stands, what was settled and what is open are told as before; only the bytes
/// under a finding that nobody disputes are gone, and the finding says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_was_found_stays() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let create = Sent::create(&scope, "p", content(&[], "a fix"));
    recorded(&store, &scope, "asker", &create).await;
    // About a request that is open; one about none; and two that disagree.
    let sent = seen(&scope, ("r", "open"), 10, Some("p"));
    let status = found(Aspect::SpecStatus, "draft", Some(&"0".repeat(40)));
    let of_open = keep(&store, &scope, "r", &sent, status).await;
    let alone = seen(&scope, ("r", "alone"), 10, None);
    let of_none = keep(&store, &scope, "r", &alone, pull("open")).await;
    let (draft, approved) = conflict(&store, &scope, None).await;
    let before = known(&store, &scope, &sender("r")).await;

    assert_eq!(make(&store, &scope, LATER).await, (1, false));
    let mut after = known(&store, &scope, &sender("r")).await;
    for one in after.iter_mut().flat_map(|one| &mut one.findings) {
        assert_eq!(one.report_removed, one.report == of_none);
        one.report_removed = false;
    }
    assert_eq!(after, before);
    // The same bytes again are refused, and are not a new report.
    let events = count(&store, "coordination_event").await;
    let again = send(&store, &scope, "r", &alone, &[pull("open")]).await;
    assert!(matches!(again, Read::Refused(_)), "{again:?}");
    assert_eq!(count(&store, "coordination_event").await, events);

    // Settled, the two may go. The settlement keeps its bytes, and with them its reason.
    let settled = decision(&scope, "s", draft, &[draft, approved], "approved");
    let answer = settle(&store, &scope, &sender("r"), &settled).await;
    assert!(matches!(answer, Read::Found(_)), "{answer:?}");
    let of_settling = count(&store, "coordination_settlement").await;
    let before = known(&store, &scope, &sender("r")).await;
    assert_eq!(make(&store, &scope, LATER).await, (2, false));
    assert_eq!(count(&store, "coordination_settlement").await, of_settling);
    let mut after = known(&store, &scope, &sender("r")).await;
    for one in after.iter_mut().flat_map(|one| &mut one.findings) {
        assert_eq!(one.report_removed, one.report != of_open);
        one.report_removed = one.report == of_none;
    }
    assert_eq!(after, before);

    // The request closes, so the last one may go; its finding stays.
    let id = Value::from(&ScopeId::of(&scope));
    let close = "UPDATE coordination_request SET work = 'cancelled' WHERE scope_id = ?1";
    run(&store, close, vec![id]).await;
    assert_eq!(make(&store, &scope, LATER).await, (1, false));
    let all = known(&store, &scope, &sender("r")).await;
    let all = all.iter().flat_map(|one| &one.findings);
    let told = all.filter(|one| one.report == of_open);
    assert_eq!(
        told.map(|one| one.report_removed).collect::<Vec<_>>(),
        [true]
    );
    assert_eq!(make(&store, &scope, LATER).await, (0, false));
    assert_eq!(decisions(&store).await.len(), 3);
    node.shutdown().await;
}

/// A report may come before its request. When its bytes went before the request came, the
/// request opens all the same and has what was found, without what that pointed to.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_may_come_after_the_bytes_of_its_report_are_gone() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let early = seen(&scope, ("r", "early"), 10, Some("p"));
    keep(&store, &scope, "r", &early, pull("open")).await;
    assert_eq!(make(&store, &scope, LATER).await, (1, false));
    let create = Sent::create(&scope, "p", content(&[], "a fix"));
    recorded(&store, &scope, "asker", &create).await;
    let all = known(&store, &scope, &sender("asker")).await;
    let all: Vec<_> = all.iter().flat_map(|one| &one.findings).collect();
    assert_eq!(all.len(), 1);
    assert!(all.iter().all(|one| one.report_removed));
    // From now on it is held and open, so a report about it keeps its bytes.
    let late = seen(&scope, ("r", "late"), 20, Some("p"));
    keep(&store, &scope, "r", &late, pull("merged")).await;
    assert_eq!(make(&store, &scope, LATER).await, (0, false));
    node.shutdown().await;
}

/// The owner frees a report about a request that is not held by erasing that request.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn erasing_a_request_that_is_not_held_frees_its_reports() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let early = seen(&scope, ("r", "early"), 10, Some("p"));
    keep(&store, &scope, "r", &early, pull("open")).await;
    assert_eq!(counted(&store, &scope).await.kept, 1);
    let request = aicortex_types::RequestId::new("p").unwrap();
    let owner: Sender = sender(scope.owner.as_str());
    aicortex_store::CoordinationEraser::erase(&store, &scope, &owner, &request, LATER)
        .await
        .unwrap();
    assert_eq!(counted(&store, &scope).await.kept, 0);
    // The id is closed for good.
    let create = Sent::create(&scope, "p", content(&[], "a fix"));
    let denial = refused(&store, &scope, &sender("asker"), &create).await;
    assert_eq!(denial, Denial::Erased);
    node.shutdown().await;
}

/// Bytes have a row for each event that brought them. So of two reports with the very same
/// bytes the older one loses its own, and the other keeps them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_report_keeps_bytes_that_an_older_one_had_too() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let sent = report(&scope, ("b", "twice"), "source-observed", None);
    let robot = Sender {
        client: Some("robot".to_owned()),
        ..sender("b")
    };
    let again = |by: Sender, at: UnixSeconds| {
        let (store, scope, sent) = (&store, &scope, &sent);
        async move {
            let occurrence = Occurrence {
                event: &sent.event,
                findings: &[],
                original: &sent.original,
            };
            let done = CoordinationReports::record(store, scope, &by, occurrence, at).await;
            done.unwrap()
        }
    };
    for (by, at) in [(sender("b"), NOW), (robot.clone(), LATER)] {
        let done = again(by, at).await;
        assert!(matches!(done, Read::Found(one) if !one.repeated));
    }
    assert_eq!(make(&store, &scope, LATER).await, (1, false));
    let (kept, lines) = (1, 2);
    assert_eq!(counted(&store, &scope).await, ReportCount { kept, lines });
    assert!(matches!(again(robot, LATER).await, Read::Found(one) if one.repeated));
    let gone = again(sender("b"), LATER).await;
    assert!(matches!(gone, Read::Refused(Denial::IdentityConflict)));
    node.shutdown().await;
}

/// Only the owner of the scope, in person.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nobody_else_makes_room() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let sent = report(&scope, ("b", "one"), "source-observed", None);
    kept(&store, &scope, "b", &sent).await;
    let mut absent = sender(scope.owner.as_str());
    absent.presence = Presence::SignedIn;
    for (by, person) in [(sender("b"), true), (absent, false)] {
        let done = CoordinationReports::make_room(&store, &scope, &by, LATER, LATER).await;
        let Ok(Room::Refused(Denial::Rule(rule))) = done else {
            panic!("not refused: {done:?}");
        };
        assert_eq!(matches!(rule, Refusal::NotPermitted { .. }), person);
        assert_eq!(matches!(rule, Refusal::NeedsPerson), !person);
    }
    assert_eq!(counted(&store, &scope).await.kept, 1);
    node.shutdown().await;
}

/// Two calls at once count each report once, and an erasure afterwards still reaches a
/// finding that let go of its bytes, on every node.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_node_has_the_same_left() {
    let nodes = three_nodes().await;
    let handles: Vec<_> = nodes.iter().map(|(store, _)| store.handle()).collect();
    let (store, scope) = (handles.first().unwrap(), scope("almanac"));
    store.migrate(aicortex_store::migrations()).await.unwrap();
    opened(store, &scope).await;
    let create = Sent::create(&scope, "p", content(&[], "a fix"));
    recorded(store, &scope, "asker", &create).await;
    let sent = seen(&scope, ("r", "1"), 10, Some("p"));
    keep(store, &scope, "r", &sent, pull("open")).await;
    let id = Value::from(&ScopeId::of(&scope));
    let close = "UPDATE coordination_request SET work = 'cancelled' WHERE scope_id = ?1";
    run(store, close, vec![id]).await;
    let other = handles.last().unwrap();
    let (one, two) = tokio::join!(make(store, &scope, LATER), make(other, &scope, LATER));
    assert_eq!(one.0 + two.0, 1);
    assert_eq!(decisions(store).await.len(), 1);
    assert_eq!(count(store, "coordination_finding").await, 1);
    let request = aicortex_types::RequestId::new("p").unwrap();
    let owner: Sender = sender(scope.owner.as_str());
    aicortex_store::CoordinationEraser::erase(store, &scope, &owner, &request, LATER)
        .await
        .unwrap();
    assert_eq!(count(store, "coordination_object").await, 0);
    for handle in &handles {
        own_copy(handle, 0).await;
    }
    for (store, _) in &nodes {
        store.shutdown().await.unwrap();
    }
}
