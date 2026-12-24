//! Enrichment (spec 034 B-4, D-33): the end a memory's text states.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use aicortex_curate::enrich::{STATED_ENDS, enrich};
use aicortex_curate::expire::expire;
use aicortex_curate::undo::undo;
use aicortex_curate::worker::Pass;
use aicortex_store::curation_runs::CurationRun;
use aicortex_store::curation_tables::{Worker, WorkerConfig};
use aicortex_store::{CurationRepo, Lifecycle, MemoryRepo, ScopeId};
use aicortex_types::{DecisionRef, Memory, MemoryId, Promotion, Scope, Status, TrustClass};
use common::{add_memory, node, person, scope};
use rahi_store::{Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::UnixSeconds;

/// 2027-01-15.
const NOW: u64 = 1_800_000_000;
/// The first second after 2027-03-01.
const END: u64 = 1_803_945_600;
const TEXT: &str = "The visitor badge is valid until 2027-03-01.";

fn at(seconds: u64) -> UnixSeconds {
    UnixSeconds::new(seconds)
}

async fn enable(store: &StoreHandle, scope: &Scope, worker: Worker, ends: Option<i64>) {
    let config = WorkerConfig {
        enabled: true,
        thresholds: ends
            .map(|value| (STATED_ENDS.to_owned(), value))
            .into_iter()
            .collect(),
        ..WorkerConfig::default()
    };
    CurationRepo::configure(store, scope, worker, &config, &person("alice"), at(NOW))
        .await
        .unwrap();
}

fn ran(pass: Pass) -> CurationRun {
    let Pass::Ran { run, .. } = pass else {
        panic!("the pass ran: {pass:?}");
    };
    *run
}

async fn note(store: &StoreHandle, scope: &Scope, text: &str) -> MemoryId {
    let (active, trust) = (Status::Active, TrustClass::Assertion);
    add_memory(store, scope, text, active, trust, NOW).await
}

async fn read(store: &StoreHandle, scope: &Scope, id: MemoryId) -> Memory {
    MemoryRepo::new()
        .get(store, scope, id)
        .await
        .unwrap()
        .unwrap()
}

#[derive(serde::Deserialize)]
struct End {
    valid_until: Option<u64>,
}

async fn end(store: &StoreHandle, scope: &Scope, id: MemoryId) -> Option<u64> {
    let rows: Vec<End> = store
        .query_consistent(
            "SELECT valid_until FROM memory WHERE scope_id = ?1 AND id = ?2",
            vec![
                Value::from(&ScopeId::of(scope)),
                Value::from(id.to_string()),
            ],
        )
        .await
        .unwrap();
    rows[0].valid_until
}

async fn set(store: &StoreHandle, scope: &Scope, id: MemoryId, until: Option<u64>) {
    let mut txn = TxnBuilder::new();
    Lifecycle::set_valid_until(&mut txn, scope, id, until.map(at));
    store.txn(txn.into_statements()).await.unwrap();
}

/// B-4, B-8: a stated end is set only where the owner asked for it by its own
/// threshold, on the memory's own scope, and the memory stays as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b4_a_stated_end_is_set_only_when_asked_for() {
    let node = node().await;
    let store = node.handle();
    let (alice, bob) = (scope("alice"), scope("bob"));
    let badge = note(&store, &alice, TEXT).await;
    let plain = note(&store, &alice, "The visitor badge is blue.").await;
    let past = note(&store, &alice, "The old pass expires on 2026-03-01.").await;
    let own = note(&store, &alice, TEXT).await;
    set(&store, &alice, own, Some(END + 5)).await;
    let decision = DecisionRef::new("dec-1").unwrap();
    let promoted = TrustClass::instruction(Promotion::new(person("alice"), decision));
    let rule = add_memory(&store, &alice, TEXT, Status::Active, promoted, NOW).await;
    let foreign = note(&store, &bob, TEXT).await;
    let later = at(NOW + 120);

    assert_eq!(enrich(&store, &alice, later).await.unwrap(), Pass::Off);
    for ends in [None, Some(0)] {
        enable(&store, &alice, Worker::Enrich, ends).await;
        assert_eq!(enrich(&store, &alice, later).await.unwrap(), Pass::Idle);
    }
    assert_eq!(end(&store, &alice, badge).await, None);

    let before = read(&store, &alice, badge).await;
    enable(&store, &alice, Worker::Enrich, Some(1)).await;
    let run = ran(enrich(&store, &alice, later).await.unwrap());
    assert_eq!((run.created, run.retired), (1, 0));
    assert_eq!(end(&store, &alice, badge).await, Some(END));
    assert_eq!(read(&store, &alice, badge).await, before);
    for id in [plain, past, rule] {
        assert_eq!(end(&store, &alice, id).await, None);
    }
    assert_eq!(end(&store, &alice, own).await, Some(END + 5));
    assert_eq!(end(&store, &bob, foreign).await, None);
    let actions = CurationRepo::actions(&store, &alice, &run.id, 0)
        .await
        .unwrap();
    assert_eq!(actions[0].action.subject, format!("{badge}:end"));
    assert_eq!(node.decisions("curation.run").await, 1);

    // Every memory is read once.
    assert_eq!(enrich(&store, &alice, later).await.unwrap(), Pass::Idle);
    node.shutdown().await;
}

/// B-5, D-33: the day itself still counts, and only an expiry pass ends the
/// memory.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d33_the_stated_day_is_the_last_one() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let badge = note(&store, &alice, TEXT).await;
    enable(&store, &alice, Worker::Enrich, Some(1)).await;
    enable(&store, &alice, Worker::Expire, None).await;
    ran(enrich(&store, &alice, at(NOW + 120)).await.unwrap());

    let last = expire(&store, &alice, at(END - 1)).await.unwrap();
    assert_eq!(last, Pass::Idle);
    assert_eq!(read(&store, &alice, badge).await.status, Status::Active);
    assert_eq!(
        ran(expire(&store, &alice, at(END)).await.unwrap()).retired,
        1
    );
    assert_eq!(read(&store, &alice, badge).await.status, Status::Expired);
    node.shutdown().await;
}

/// B-7, D-33: an undo removes the ends the run set, leaves one that was moved
/// since, and the run does not set them again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d33_an_undone_end_is_not_set_again() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let owner = person("alice");
    let badge = note(&store, &alice, TEXT).await;
    let moved = note(&store, &alice, "The pool card expires on 2027-03-01.").await;
    enable(&store, &alice, Worker::Enrich, Some(1)).await;
    let run = ran(enrich(&store, &alice, at(NOW + 120)).await.unwrap());
    assert_eq!(run.created, 2);
    set(&store, &alice, moved, Some(END + 5)).await;

    let done = undo(&store, &alice, &run.id, &owner, at(NOW + 180))
        .await
        .unwrap();
    assert_eq!((done.restored, done.withdrawn), (0, 1));
    assert_eq!(done.left, vec![format!("{moved}:end")]);
    assert_eq!(end(&store, &alice, badge).await, None);
    assert_eq!(read(&store, &alice, badge).await.status, Status::Active);
    assert_eq!(end(&store, &alice, moved).await, Some(END + 5));
    let again = undo(&store, &alice, &run.id, &owner, at(NOW + 190))
        .await
        .unwrap();
    assert_eq!((again.withdrawn, again.left.len()), (0, 1));

    // Both change, so the worker reads them again.
    let touched = Statement::with_params(
        "UPDATE memory SET updated = ?2 WHERE scope_id = ?1",
        vec![
            Value::from(&ScopeId::of(&alice)),
            Value::Integer(i64::try_from(NOW + 200).unwrap()),
        ],
    );
    store.txn(vec![touched]).await.unwrap();
    let run = ran(enrich(&store, &alice, at(NOW + 400)).await.unwrap());
    assert_eq!(run.created, 0);
    assert_eq!(end(&store, &alice, badge).await, None);
    node.shutdown().await;
}

/// D-33: an undo reads the date again. Where the text gives none now, or
/// another, the end stays and the answer says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d33_an_undo_removes_only_the_end_the_text_still_states() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let same = note(&store, &alice, TEXT).await;
    let none = note(&store, &alice, "The pool card expires on 2027-03-01.").await;
    let other = note(&store, &alice, "The parking pass expires on 2027-03-01.").await;
    enable(&store, &alice, Worker::Enrich, Some(1)).await;
    let run = ran(enrich(&store, &alice, at(NOW + 120)).await.unwrap());
    assert_eq!(run.created, 3);
    // Nothing edits a body; this stands for a version that reads it otherwise.
    for (id, text) in [
        (none, "The pool card is green."),
        (other, "The parking pass expires on 2027-04-01."),
    ] {
        let reworded = Statement::with_params(
            "UPDATE memory SET record = json_set(record, '$.body.text', ?2) WHERE id = ?1",
            vec![Value::from(id.to_string()), Value::from(text)],
        );
        store.txn(vec![reworded]).await.unwrap();
        assert_eq!(read(&store, &alice, id).await.body.text, text);
    }

    let done = undo(&store, &alice, &run.id, &person("alice"), at(NOW + 180))
        .await
        .unwrap();
    assert_eq!((done.restored, done.withdrawn), (0, 1));
    let mut left = done.left;
    left.sort_unstable();
    let mut kept = vec![format!("{none}:end"), format!("{other}:end")];
    kept.sort_unstable();
    assert_eq!(left, kept);
    assert_eq!(end(&store, &alice, same).await, None);
    for id in [none, other] {
        assert_eq!(end(&store, &alice, id).await, Some(END));
    }
    node.shutdown().await;
}
