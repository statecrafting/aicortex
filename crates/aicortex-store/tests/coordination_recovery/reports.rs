//! What is reported moves nothing, is kept once, and has room of its own (spec 045
//! B-2, B-8, D-37).

use aicortex_store::{
    Action, Asked, CoordinationEraser, CoordinationReader, CoordinationReports, Denial,
    MAX_REPORT_LINES, MAX_REPORTS, Occurrence, Read, Relation, ReportCount, Reported, ScopeId,
    Sender,
};
use aicortex_types::{RequestId, Scope, WorkState};
use rahi_store::{Statement, StoreHandle, Value};
use serde_json::json;

use super::{common::Fixture, coordination_support::*};

/// A report of `kind` about a revision of a request, or about none.
pub fn report(
    scope: &Scope,
    (by, id): (&str, &str),
    kind: &str,
    about: Option<(&str, u32)>,
) -> Sent {
    let any = Asked::Act(Action::Report);
    let mut sent = Sent::new(scope, (by, id), ("work-reported", "p", None), any);
    let mut event = serde_json::to_value(&sent.event).unwrap();
    *event.pointer_mut("/type").unwrap() = json!(format!("aicortex.coordination.{kind}.v1"));
    *event.pointer_mut("/data/kind").unwrap() = json!(kind);
    let data = event.pointer_mut("/data").unwrap().as_object_mut().unwrap();
    if kind == "source-observed" || kind == "observation-corrected" {
        let evidence = json!([{ "kind": "uncommitted", "checkout": "run-1",
            "repository": "https://github.com/statecrafting/rahi" }]);
        data.insert("evidence".to_owned(), evidence);
    }
    if kind == "observation-corrected" {
        let before = json!([{ "source": "urn:test:cli", "id": "before" }]);
        data.insert("supersedes".to_owned(), before);
    }
    data.remove("request");
    if let Some((request, revision)) = about {
        let about = json!({ "id": request, "revision": revision });
        data.insert("request".to_owned(), about);
    }
    sent.original = serde_json::to_vec(&json!({ "event": event })).unwrap();
    sent.event = serde_json::from_value(event).unwrap();
    sent
}

async fn record(store: &StoreHandle, scope: &Scope, by: &Sender, sent: &Sent) -> Read<Reported> {
    let occurrence = Occurrence {
        event: &sent.event,
        findings: &[],
        original: &sent.original,
    };
    CoordinationReports::record(store, scope, by, occurrence, NOW)
        .await
        .unwrap()
}

pub async fn kept(store: &StoreHandle, scope: &Scope, by: &str, sent: &Sent) -> Reported {
    match record(store, scope, &sender(by), sent).await {
        Read::Found(reported) => reported,
        other => panic!("not kept: {other:?}"),
    }
}

async fn denied(store: &StoreHandle, scope: &Scope, by: &Sender, sent: &Sent) -> Denial {
    let before = counts(store).await;
    let answer = record(store, scope, by, sent).await;
    assert_eq!(counts(store).await, before, "a refusal wrote something");
    match answer {
        Read::Refused(denial) => denial,
        other => panic!("not refused: {other:?}"),
    }
}

/// The ids of the events that a caller is shown.
async fn shown(store: &StoreHandle, scope: &Scope, by: &str) -> Vec<String> {
    let by = sender(by);
    let start = match CoordinationReader::snapshot(store, scope, &by, "start").await {
        Ok(Read::Found(snapshot)) => snapshot.position.to_string(),
        other => panic!("no snapshot: {other:?}"),
    };
    let mut parts = start.splitn(3, '.');
    let (view, _, epoch) = (parts.next(), parts.next(), parts.next());
    let zero = format!("{}.0.{}", view.unwrap(), epoch.unwrap());
    let zero = zero.parse().unwrap();
    match CoordinationReader::changes(store, scope, &by, "main", Some(&zero), 100).await {
        Ok(Read::Found(page)) => {
            let ids = page.changes.iter().map(|one| one.event.id.as_str());
            ids.map(str::to_owned).collect()
        }
        other => panic!("no changes: {other:?}"),
    }
}

/// B-8: whatever a report says happened, the request is where it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_report_of_any_kind_moves_nothing() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let create = Sent::create(&scope, "p", content(&[], "a fix"));
    recorded(&store, &scope, "asker", &create).await;
    let requests = count(&store, "coordination_request").await;
    for kind in [
        "request-created",
        "request-revised",
        "delivery-acknowledged",
        "delivery-declined",
        "work-accepted",
        "work-blocked",
        "work-reported",
        "request-resolved",
        "request-cancelled",
        "executor-stopped",
        "source-observed",
        "observation-corrected",
    ] {
        let sent = report(&scope, ("r", kind), kind, Some(("p", 1)));
        let answer = kept(&store, &scope, "r", &sent).await;
        assert_eq!(
            (answer.relation, answer.repeated),
            (Relation::Current, false)
        );
    }
    let seen = CoordinationReader::snapshot(&store, &scope, &sender("a"), "main").await;
    let Ok(Read::Found(seen)) = seen else {
        panic!("no snapshot");
    };
    let one = seen.requests.first().unwrap();
    assert_eq!((one.work, one.version), (WorkState::Open, 1));
    assert_eq!(count(&store, "coordination_request").await, requests);

    // Only this store says that something was erased.
    let erased = report(&scope, ("r", "e"), "content-erased", Some(("p", 1)));
    let denial = denied(&store, &scope, &sender("r"), &erased).await;
    assert_eq!(denial, Denial::Contradiction { field: "kind" });
    node.shutdown().await;
}

/// C01, C02: the same bytes are kept once, and other bytes under the same source and
/// id are a conflict, as is a step that was sent with them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c01_c02_a_report_is_kept_once() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let sent = report(&scope, ("a", "one"), "source-observed", None);
    let first = kept(&store, &scope, "a", &sent).await;
    assert_eq!((first.seq, first.relation), (1, Relation::NoRequest));
    let before = counts(&store).await;
    let again = kept(&store, &scope, "a", &sent).await;
    assert_eq!(counts(&store).await, before);
    assert!(again.repeated);
    assert_eq!((again.seq, again.recorded), (first.seq, first.recorded));

    let mut other = sent.clone();
    other.original.push(b' ');
    let denial = denied(&store, &scope, &sender("a"), &other).await;
    assert_eq!(denial, Denial::IdentityConflict);
    // Somebody else's source and id are their own.
    let theirs = report(&scope, ("b", "one"), "source-observed", None);
    assert!(!kept(&store, &scope, "b", &theirs).await.repeated);

    // The very bytes of a report are no step, and those of a step no report.
    let create = Sent::create(&scope, "p", content(&[], "a fix"));
    kept(&store, &scope, "asker", &create).await;
    let denial = refused(&store, &scope, &sender("asker"), &create).await;
    assert_eq!(denial, Denial::IdentityConflict);
    let create = Sent::create(&scope, "q", content(&[], "a fix"));
    recorded(&store, &scope, "asker", &create).await;
    let denial = denied(&store, &scope, &sender("asker"), &create).await;
    assert_eq!(denial, Denial::IdentityConflict);
    node.shutdown().await;
}

/// C05, C11: a late report is kept as history, and says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c05_c11_a_report_says_how_its_request_stands() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let create = Sent::create(&scope, "p", content(&[], "a fix"));
    recorded(&store, &scope, "asker", &create).await;
    let revise = Asked::Act(Action::Revise(Box::new(content(&[], "another fix"))));
    let what = ("request-revised", "p", Some(1));
    let revise = Sent::new(&scope, ("asker", "revise"), what, revise);
    recorded(&store, &scope, "asker", &revise).await;

    let about = |id: &str, of: (&str, u32)| report(&scope, ("a", id), "work-reported", Some(of));
    for (id, of, relation) in [
        ("late", ("p", 1), Relation::EarlierRevision),
        ("now", ("p", 2), Relation::Current),
        ("early", ("p", 3), Relation::UnknownRequest),
        ("nowhere", ("x", 1), Relation::UnknownRequest),
    ] {
        let answer = kept(&store, &scope, "a", &about(id, of)).await;
        assert_eq!(answer.relation, relation, "{id}");
    }
    let mut cancel = Sent::new(
        &scope,
        ("asker", "cancel"),
        ("request-cancelled", "p", Some(2)),
        Asked::Act(Action::Cancel),
    );
    let mut event = serde_json::to_value(&cancel.event).unwrap();
    *event.pointer_mut("/data/request/revision").unwrap() = json!(2);
    cancel.event = serde_json::from_value(event).unwrap();
    cancel.original = serde_json::to_vec(&json!({ "event": cancel.event })).unwrap();
    recorded(&store, &scope, "asker", &cancel).await;
    let after = kept(&store, &scope, "a", &about("after", ("p", 2))).await;
    assert_eq!(after.relation, Relation::Closed);
    // The same report is told how it stands now, with the receipt it had.
    let again = kept(&store, &scope, "a", &about("now", ("p", 2))).await;
    assert_eq!((again.repeated, again.relation), (true, Relation::Closed));
    node.shutdown().await;
}

/// C13: a sender learns nothing of what it does not see, and sees its own reports.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c13_a_report_tells_its_sender_only_what_it_sees() {
    let node = Fixture::migrated().await;
    let (store, scope, other) = (node.handle(), scope("almanac"), scope("bestiary"));
    opened(&store, &scope).await;
    opened(&store, &other).await;
    run(
        &store,
        "INSERT INTO coordination_grant (scope_id, subject, client, role, repository, may_cancel,
             granted_by, granted) VALUES (?1, 'c', '', 'recipient', 'site', 0, 'quillfeather', 1)",
        vec![Value::from(&ScopeId::of(&scope))],
    )
    .await;
    let create = Sent::create(&scope, "p", content(&[], "a fix"));
    recorded(&store, &scope, "asker", &create).await;
    let about = report(&scope, ("c", "c-p"), "work-reported", Some(("p", 1)));
    let answer = kept(&store, &scope, "c", &about).await;
    assert_eq!(answer.relation, Relation::UnknownRequest);
    let loose = report(&scope, ("a", "a-loose"), "source-observed", None);
    kept(&store, &scope, "a", &loose).await;

    assert_eq!(shown(&store, &scope, "c").await, ["c-p"]);
    assert_eq!(shown(&store, &scope, "b").await, ["create-p", "c-p"]);
    let all = ["create-p", "c-p", "a-loose"];
    assert_eq!(shown(&store, &scope, "a").await, all);
    assert_eq!(shown(&store, &scope, "r").await, all);
    // One client of a subject is not shown what another of its clients sent.
    let elsewhere = Sender {
        client: Some("robot".to_owned()),
        ..sender("a")
    };
    let page = CoordinationReader::snapshot(&store, &scope, &elsewhere, "main").await;
    let Ok(Read::Found(_)) = page else {
        panic!("no snapshot");
    };

    // Without a grant, with somebody else's name, or in another scope: nothing.
    let mine = report(&scope, ("x", "x"), "source-observed", None);
    let denial = denied(&store, &scope, &sender("x"), &mine).await;
    assert_eq!(denial, Denial::NoGrant);
    let owner = report(&scope, (scope.owner.as_str(), "o"), "source-observed", None);
    let denial = denied(&store, &scope, &sender(scope.owner.as_str()), &owner).await;
    assert_eq!(denial, Denial::NoGrant);
    let forged = report(&scope, ("b", "forged"), "source-observed", None);
    let denial = denied(&store, &scope, &sender("a"), &forged).await;
    assert_eq!(denial, Denial::Contradiction { field: "actor" });
    let moved = report(&scope, ("a", "moved"), "source-observed", None);
    let denial = denied(&store, &other, &sender("a"), &moved).await;
    assert_eq!(denial, Denial::Contradiction { field: "scope" });
    node.shutdown().await;
}

/// C14, B-11: what was erased does not come back as a report, and the bytes of the
/// reports about it went with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c14_an_erased_request_is_not_reported_on_again() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let create = Sent::create(&scope, "p", content(&[], "a fix"));
    recorded(&store, &scope, "asker", &create).await;
    let sent = report(&scope, ("a", "one"), "work-reported", Some(("p", 1)));
    kept(&store, &scope, "a", &sent).await;
    let request = RequestId::new("p").unwrap();
    CoordinationEraser::erase(&store, &scope, &sender(scope.owner.as_str()), &request, NOW)
        .await
        .unwrap();
    assert_eq!(count(&store, "coordination_object").await, 0);
    let again = report(&scope, ("a", "two"), "request-created", Some(("p", 1)));
    for sent in [&sent, &again] {
        let denial = denied(&store, &scope, &sender("a"), sent).await;
        assert_eq!(denial, Denial::Erased);
    }
    node.shutdown().await;
}

/// Put `many` reports into a scope with one event, with their bytes or without.
pub async fn flood(store: &StoreHandle, scope: &Scope, many: u32, bytes: bool) {
    let with = vec![Value::from(&ScopeId::of(scope)), Value::from(many)];
    let numbers =
        "WITH RECURSIVE n (at) AS (SELECT 1 UNION ALL SELECT at + 1 FROM n WHERE at < ?2)";
    let objects = format!(
        "INSERT INTO coordination_object (scope_id, object_id, kind, bytes, algorithm, digest)
         {numbers} SELECT ?1, 'o' || at, 'original', x'7b7d', 'sha256', 'd' FROM n"
    );
    let events = format!(
        "INSERT INTO coordination_event (scope_id, seq, subject, client, source, event_id, kind,
             conversation, original, recorded)
         {numbers} SELECT ?1, at + 1, 'b', '', 'urn:test:flood', 'n' || at, 'source-observed',
             'slash', 'o' || at, 5 FROM n"
    );
    let head = "UPDATE coordination_head SET seq = ?2 + 1 WHERE scope_id = ?1".to_owned();
    let all = bytes.then_some(objects).into_iter().chain([events, head]);
    let all = all.map(|sql| Statement::with_params(sql, with.clone()));
    store.txn(all.collect()).await.unwrap();
}

/// C16: a scope that is full of reports still takes a request and its steps, and a repeat
/// of a report that is kept still gets its receipt.
async fn goes_on(store: &StoreHandle, scope: &Scope, held: &Sent) {
    assert!(kept(store, scope, "b", held).await.repeated);
    let create = Sent::create(scope, "q", content(&[], "a fix"));
    recorded(store, scope, "asker", &create).await;
    let cancel = Sent::new(
        scope,
        ("asker", "cancel"),
        ("request-cancelled", "q", Some(1)),
        Asked::Act(Action::Cancel),
    );
    let work = recorded(store, scope, "asker", &cancel).await;
    assert_eq!(work, WorkState::Cancelled);
}

/// D-49: a report whose bytes are gone takes the room of none, so the erasure of a
/// request makes room at once. Its line stays and is counted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_report_without_its_bytes_makes_room() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let create = Sent::create(&scope, "p", content(&[], "a fix"));
    recorded(&store, &scope, "asker", &create).await;
    flood(&store, &scope, MAX_REPORTS - 1, true).await;
    let about = report(&scope, ("b", "about"), "source-observed", Some(("p", 1)));
    kept(&store, &scope, "b", &about).await;
    let over = report(&scope, ("b", "over"), "source-observed", None);
    let what = "reports";
    let most = u64::from(MAX_REPORTS);
    let full = Denial::Limit { what, most };
    assert_eq!(denied(&store, &scope, &sender("b"), &over).await, full);
    goes_on(&store, &scope, &about).await;
    assert_eq!(denied(&store, &scope, &sender("b"), &over).await, full);

    let request = RequestId::new("p").unwrap();
    let owner = sender(scope.owner.as_str());
    let done = CoordinationEraser::erase(&store, &scope, &owner, &request, NOW).await;
    done.unwrap();
    kept(&store, &scope, "b", &over).await;
    let count = CoordinationReports::count(&store, ScopeId::of(&scope).as_str()).await;
    let lines = most + 1;
    assert_eq!(count.unwrap(), ReportCount { kept: most, lines });
    node.shutdown().await;
}

/// D-49: the lines have a limit of their own, by its own name, and it is counted too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_scope_full_of_lines_takes_no_report() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let create = Sent::create(&scope, "p", content(&[], "a fix"));
    recorded(&store, &scope, "asker", &create).await;
    flood(&store, &scope, MAX_REPORT_LINES - 1, false).await;
    let last = report(&scope, ("b", "last"), "source-observed", None);
    let begun = std::time::Instant::now();
    kept(&store, &scope, "b", &last).await;
    println!(
        "a report into {MAX_REPORT_LINES} lines: {:?}",
        begun.elapsed()
    );
    let _ = CoordinationReports::take_refused();
    let over = report(&scope, ("b", "over"), "source-observed", None);
    let what = "lines of reports";
    let most = u64::from(MAX_REPORT_LINES);
    let full = Denial::Limit { what, most };
    assert_eq!(denied(&store, &scope, &sender("b"), &over).await, full);
    assert!(CoordinationReports::take_refused() >= 1);
    goes_on(&store, &scope, &last).await;
    assert_eq!(denied(&store, &scope, &sender("b"), &over).await, full);
    node.shutdown().await;
}
