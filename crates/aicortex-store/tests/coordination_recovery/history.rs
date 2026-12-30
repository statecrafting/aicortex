//! Imported history is kept apart from what this scope recorded, and goes with what it is
//! about (spec 045 B-11, D-45).

use aicortex_store::coordination_history::{ARCHIVE_CLIENT, erasure_of, kept_of};
use aicortex_store::{
    Archived, Authority, Claim, CoordinationEraser, CoordinationReader, CoordinationReports,
    Denial, Eraser, HistoryBatch, Placed, RequestErasure, ScopeId,
};
use aicortex_types::{CoordinationKind, RequestId, Scope, WorkState};
use rahi_store::{StoreHandle, Value};
use rahi_types::Error;

use super::{common, coordination_support::*};

const ARCHIVE: &str = "0f";
/// What the gate holds back. In two parts, so that no scanner takes it for a real one.
const TOKEN: &str = concat!("AKIA", "4QD7XZLM2VNBKTRW");

fn claim(by: &str) -> Claim {
    Claim {
        by: by.to_owned(),
        client: "desk".to_owned(),
        seq: 7,
        recorded: 12,
        revision: Some(1),
        version: Some(1),
        work: Some(WorkState::Open),
    }
}

/// Offer events in one batch, commit it, and say what became of each.
async fn offer(store: &StoreHandle, scope: &Scope, all: &[(&Sent, &Claim)]) -> Vec<Placed> {
    let by = sender("quillfeather");
    let mut batch = HistoryBatch::open(store, scope, &by, ARCHIVE, NOW)
        .await
        .unwrap();
    let mut placed = Vec::new();
    for (sent, claim) in all {
        let archived = Archived {
            event: &sent.event,
            original: &sent.original,
            claim,
        };
        placed.push(batch.take(archived).await.unwrap());
    }
    let statements = batch.into_statements().unwrap();
    if !statements.is_empty() {
        store.txn(statements).await.unwrap();
    }
    placed
}

async fn erase(store: &StoreHandle, scope: &Scope, request: &str) -> RequestErasure {
    let by = aicortex_store::Sender {
        subject: scope.owner.clone(),
        client: None,
        presence: aicortex_store::Presence::Person,
    };
    let id = RequestId::new(request).unwrap();
    CoordinationEraser::erase(store, scope, &by, &id, NOW)
        .await
        .unwrap()
}

/// History is no report and no request, is known by whom it claims to be from, and is
/// told apart where it is read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn history_is_kept_once_and_told_apart() {
    let node = common::node().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let here = Sent::create(&scope, "q", content(&[], "a fix"));
    recorded(&store, &scope, "asker", &here).await;
    let old = Sent::create(&scope, "old", content(&[], "a fix"));

    // What this scope recorded itself is known by its own sender.
    let mut own = claim("asker");
    own.client = sender("asker").client.unwrap_or_default();
    let (one, two) = (claim("asker"), claim("another"));
    let all = [(&here, &own), (&old, &one), (&old, &two), (&old, &one)];
    let placed = offer(&store, &scope, &all).await;
    let expected = [Placed::Known, Placed::Stored, Placed::Stored, Placed::Known];
    assert_eq!(placed, expected);
    let mut changed = Sent::create(&scope, "old", content(&[], "a fix"));
    changed.original.push(b' ');
    let placed = offer(&store, &scope, &[(&changed, &one), (&old, &two)]).await;
    assert_eq!(placed, [Placed::Other, Placed::Known]);
    assert_eq!(kept_of(&store, &scope, ARCHIVE).await.unwrap(), 2);

    let id = ScopeId::of(&scope);
    let reports = CoordinationReports::count(&store, id.as_str()).await;
    assert_eq!(reports.unwrap().lines, 0);
    assert_eq!(count(&store, "coordination_request").await, 1);
    let reader = sender("asker");
    let read = CoordinationReader::snapshot(&store, &scope, &reader, "main").await;
    let aicortex_store::Read::Found(snapshot) = read.unwrap() else {
        panic!("the asker holds a grant");
    };
    let start = snapshot.position.to_string();
    let (view, rest) = start.split_once('.').unwrap();
    let (_, epoch) = rest.split_once('.').unwrap();
    let start = format!("{view}.0.{epoch}").parse().unwrap();
    let page = CoordinationReader::changes(&store, &scope, &reader, "main", Some(&start), 100);
    let aicortex_store::Read::Found(page) = page.await.unwrap() else {
        panic!("the start is a position");
    };
    let told: Vec<_> = page
        .changes
        .iter()
        .map(|change| (change.archived, change.version, change.claim.clone()))
        .collect();
    let expected = [
        (false, Some(1), None),
        (true, None, Some(one)),
        (true, None, Some(two)),
    ];
    assert_eq!(told, expected);
    node.shutdown().await;
}

/// Both erasures reach history: that of a request also when nothing else tells of it, and
/// then its id does not come back either way.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn both_erasures_reach_history() {
    let node = common::node().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let here = Sent::create(&scope, "q", content(&[], "a fix"));
    recorded(&store, &scope, "asker", &here).await;
    let old = Sent::create(&scope, "old", content(&[], "a fix"));
    let (one, two) = (claim("asker"), claim("another"));
    let all = [(&here, &two), (&old, &one), (&old, &two)];
    let placed = offer(&store, &scope, &all).await;
    assert_eq!(placed, [Placed::Stored; 3]);

    assert_eq!(
        erase(&store, &scope, "q").await,
        RequestErasure::Erased { cancelled: true }
    );
    assert_eq!(count(&store, "coordination_history").await, 2);
    assert_eq!(count(&store, "coordination_object").await, 2);
    let done = RequestErasure::Erased { cancelled: false };
    assert_eq!(erase(&store, &scope, "old").await, done);
    assert_eq!(
        erase(&store, &scope, "old").await,
        RequestErasure::Unchanged
    );
    let unknown = RequestErasure::Refused(Denial::UnknownRequest);
    assert_eq!(erase(&store, &scope, "none").await, unknown);
    for table in ["coordination_history", "coordination_object"] {
        assert_eq!(count(&store, table).await, 0, "{table}");
    }
    let placed = offer(&store, &scope, &all).await;
    assert_eq!(placed, [Placed::Erased; 3]);
    let again = Sent::create(&scope, "old", content(&[], "something else"));
    let denial = refused(&store, &scope, &sender("asker"), &again).await;
    assert_eq!(denial, Denial::Erased);
    let id = ScopeId::of(&scope);
    let reports = CoordinationReports::count(&store, id.as_str()).await;
    assert_eq!(reports.unwrap().lines, 0);

    // A batch that was read before the erasure of the scope does not commit after it.
    let third = Sent::create(&scope, "third", content(&[], "a fix"));
    offer(&store, &scope, &[(&third, &one)]).await;
    let by = sender("quillfeather");
    let late = Sent::create(&scope, "late", content(&[], "a fix"));
    let mut batch = HistoryBatch::open(&store, &scope, &by, ARCHIVE, NOW)
        .await
        .unwrap();
    let archived = Archived {
        event: &late.event,
        original: &late.original,
        claim: &one,
    };
    assert_eq!(batch.take(archived).await.unwrap(), Placed::Stored);
    assert_eq!(erasure_of(&store, &scope).await.unwrap(), None);
    let authority = Authority::of(scope.owner.clone()).because("subject_request");
    Eraser::new()
        .erase_scope(&store, &node.ledger, &scope, &authority, 100, NOW)
        .await
        .unwrap();
    assert!(erasure_of(&store, &scope).await.unwrap().is_some());
    let late = store.txn(batch.into_statements().unwrap()).await;
    assert!(matches!(late, Err(Error::Conflict(_))), "{late:?}");
    for table in ["history", "object", "event", "head"] {
        let table = format!("coordination_{table}");
        assert_eq!(count(&store, &table).await, 0, "{table}");
    }
    node.shutdown().await;
}

/// D-45: to import again into an erased scope is a decision about events. With none there
/// is none, and the scope stays without coordination.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deciding_to_import_nothing_leaves_an_erased_scope_as_it_is() {
    let node = common::node().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    let (old, one) = (
        Sent::create(&scope, "old", content(&[], "a fix")),
        claim("asker"),
    );
    offer(&store, &scope, &[(&old, &one)]).await;
    let authority = Authority::of(scope.owner.clone()).because("subject_request");
    Eraser::new()
        .erase_scope(&store, &node.ledger, &scope, &authority, 100, NOW)
        .await
        .unwrap();
    let by = sender("quillfeather");
    let mut batch = HistoryBatch::open(&store, &scope, &by, ARCHIVE, NOW)
        .await
        .unwrap();
    batch.decide_again().unwrap();
    assert!(batch.into_statements().unwrap().is_empty());
    assert_eq!(count(&store, "coordination_head").await, 0);
    assert!(erasure_of(&store, &scope).await.unwrap().is_some());

    let mut batch = HistoryBatch::open(&store, &scope, &by, ARCHIVE, NOW)
        .await
        .unwrap();
    let archived = Archived {
        event: &old.event,
        original: &old.original,
        claim: &one,
    };
    assert_eq!(batch.take(archived).await.unwrap(), Placed::Stored);
    batch.decide_again().unwrap();
    store.txn(batch.into_statements().unwrap()).await.unwrap();
    assert_eq!(count(&store, "coordination_history").await, 1);
    // That it was erased stays on record, so the next archive needs a decision too.
    assert!(erasure_of(&store, &scope).await.unwrap().is_some());
    node.shutdown().await;
}

/// D-38, D-45: what the gate holds back can be checked against its record, also when it is
/// all that came. Its key needs the scope's head, which is there with no event.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refusal_alone_keeps_its_key() {
    let node = common::node().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    let held = Sent::create(&scope, "held", content(&[], TOKEN));
    let placed = offer(&store, &scope, &[(&held, &claim("asker"))]).await;
    assert_eq!(placed, [Placed::Withheld]);
    for (table, rows) in [
        ("decision_outbox", 1),
        ("decision_key", 1),
        ("coordination_event", 0),
        ("coordination_history", 0),
        ("coordination_object", 0),
    ] {
        assert_eq!(count(&store, table).await, rows, "{table}");
    }
    let old = Sent::create(&scope, "old", content(&[], "a fix"));
    let placed = offer(&store, &scope, &[(&old, &claim("asker"))]).await;
    assert_eq!(placed, [Placed::Stored]);
    node.shutdown().await;
}

/// The mark of history is on the event, and its sender is whoever imported it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_sender_of_history_is_whoever_imported_it() {
    #[derive(serde::Deserialize)]
    struct Row {
        subject: String,
        client: String,
        kind: String,
        archived: i64,
    }
    let node = common::node().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    // The scope has no coordination yet.
    let old = Sent::create(&scope, "old", content(&[], "a fix"));
    let placed = offer(&store, &scope, &[(&old, &claim("asker"))]).await;
    assert_eq!(placed, [Placed::Stored]);
    let sql = "SELECT subject, client, kind, archived FROM coordination_event WHERE scope_id = ?1";
    let of = vec![Value::from(&ScopeId::of(&scope))];
    let rows: Vec<Row> = store.query_consistent(sql, of).await.unwrap();
    let row = rows.first().unwrap();
    assert_eq!((row.subject.as_str(), row.archived), ("quillfeather", 1));
    assert_eq!(row.kind, CoordinationKind::RequestCreated.label());
    let digest = row.client.strip_prefix(ARCHIVE_CLIENT).unwrap();
    assert_eq!(digest.len(), 64);
    assert_eq!(count(&store, "coordination_grant").await, 0);
    node.shutdown().await;
}

/// The schema removes what an archive says of an event with the bytes of that event and
/// with the scope's head, on every node.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_schema_removes_claims_on_every_node() {
    let nodes = common::three_nodes().await;
    let handles: Vec<_> = nodes.iter().map(|(store, _)| store.handle()).collect();
    let store = handles.first().unwrap();
    store.migrate(aicortex_store::migrations()).await.unwrap();
    for (key, sql) in [
        ("one", "DELETE FROM coordination_object WHERE scope_id = ?1"),
        ("two", "DELETE FROM coordination_head WHERE scope_id = ?1"),
    ] {
        let scope = scope(key);
        let old = Sent::create(&scope, "old", content(&[], "a fix"));
        let placed = offer(store, &scope, &[(&old, &claim("asker"))]).await;
        assert_eq!(placed, [Placed::Stored]);
        for handle in &handles {
            own_copy(handle, 1).await;
        }
        run(store, sql, vec![Value::from(&ScopeId::of(&scope))]).await;
        for handle in &handles {
            own_copy(handle, 0).await;
        }
    }
    for (store, _) in &nodes {
        store.shutdown().await.unwrap();
    }
}

/// Wait until this node's own copy has so many claims.
async fn own_copy(store: &StoreHandle, claims: usize) {
    let sql = "SELECT seq FROM coordination_history WHERE scope_id IS NOT NULL";
    let mut left = usize::MAX;
    for _ in 0..200 {
        let rows: Vec<serde::de::IgnoredAny> = store.query(sql, vec![]).await.unwrap();
        left = rows.len();
        if left == claims {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("{left} claims, and not {claims}");
}
