//! Enrichment (spec 034 B-4, D-33, D-37): the end a memory's text states.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use aicortex_curate::enrich::enrich;
use aicortex_curate::expire::expire;
use aicortex_curate::worker::Pass;
use aicortex_curate::{
    Resolution, ReviewFilter, ReviewItem, ReviewKind, ReviewQueue, ReviewState, Reviewer,
};
use aicortex_store::curation_runs::CurationRun;
use aicortex_store::curation_tables::{Worker, WorkerConfig};
use aicortex_store::{CurationRepo, Lifecycle, MemoryRepo, ScopeId};
use aicortex_types::{Memory, MemoryId, Scope, Status, TrustClass};
use common::{add_memory, node, person, scope};
use rahi_store::{Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, UnixSeconds};

/// 2027-01-15.
const NOW: u64 = 1_800_000_000;
/// The first second after 2027-03-01.
const END: u64 = 1_803_945_600;
const TEXT: &str = "The visitor badge is valid until 2027-03-01.";

fn at(seconds: u64) -> UnixSeconds {
    UnixSeconds::new(seconds)
}

/// Every memory of the scope changes, so the worker reads it again.
async fn touch(store: &StoreHandle, scope: &Scope, when: u64) {
    let touched = Statement::with_params(
        "UPDATE memory SET updated = ?2 WHERE scope_id = ?1",
        vec![
            Value::from(&ScopeId::of(scope)),
            Value::Integer(i64::try_from(when).unwrap()),
        ],
    );
    store.txn(vec![touched]).await.unwrap();
}

async fn enable(store: &StoreHandle, scope: &Scope, worker: Worker) {
    let config = WorkerConfig {
        enabled: true,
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

/// The one item that waits for an answer.
async fn asked(store: &StoreHandle, scope: &Scope) -> Option<ReviewItem> {
    let filter = ReviewFilter {
        state: Some(ReviewState::Open),
        ..ReviewFilter::default()
    };
    let page = ReviewQueue::new()
        .list(store, scope, filter, None, None)
        .await;
    let mut items = page.unwrap().items;
    assert!(items.len() < 2, "{items:?}");
    items.pop()
}

/// B-4, B-8, D-37: a stated date raises a question about the memory, in its own
/// scope, and nothing about the memory changes until a person answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b4_a_stated_end_is_a_question_and_changes_nothing() {
    let node = node().await;
    let store = node.handle();
    let (alice, bob) = (scope("alice"), scope("bob"));
    let badge = note(&store, &alice, TEXT).await;
    note(&store, &alice, "The visitor badge is blue.").await;
    note(&store, &alice, "The old pass expires on 2026-03-01.").await;
    let own = note(&store, &alice, TEXT).await;
    set(&store, &alice, own, Some(END + 5)).await;
    let promoted = common::promoted("alice", "dec-1");
    add_memory(&store, &alice, TEXT, Status::Active, promoted, NOW).await;
    note(&store, &bob, TEXT).await;
    let later = at(NOW + 120);

    assert_eq!(enrich(&store, &alice, later).await.unwrap(), Pass::Off);
    assert_eq!(asked(&store, &alice).await, None);
    let before = read(&store, &alice, badge).await;
    enable(&store, &alice, Worker::Enrich).await;
    let run = ran(enrich(&store, &alice, later).await.unwrap());
    assert_eq!((run.created, run.retired), (0, 0));
    let item = asked(&store, &alice).await.unwrap();
    assert_eq!(
        (item.kind, item.subject),
        (ReviewKind::StatedEnd, badge.to_string())
    );
    assert_eq!(end(&store, &alice, badge).await, None);
    assert_eq!(read(&store, &alice, badge).await, before);
    assert_eq!(asked(&store, &bob).await, None);
    let actions = CurationRepo::actions(&store, &alice, &run.id, 0).await;
    assert!(actions.unwrap().is_empty());

    // Every memory is read once.
    assert_eq!(enrich(&store, &alice, later).await.unwrap(), Pass::Idle);
    node.shutdown().await;
}

/// B-5, D-37: a person's yes sets the end. The day itself still counts, and
/// only an expiry pass ends the memory.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d37_a_yes_ends_the_memory_after_the_stated_day() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let badge = note(&store, &alice, TEXT).await;
    enable(&store, &alice, Worker::Enrich).await;
    enable(&store, &alice, Worker::Expire).await;
    ran(enrich(&store, &alice, at(NOW + 120)).await.unwrap());
    let item = asked(&store, &alice).await.unwrap();
    let before = read(&store, &alice, badge).await;

    let reviewer = Reviewer::new(&store, &node.ledger, common::grant::grant());
    let (by, now) = (person("alice"), at(NOW + 180));
    let done = reviewer.resolve(&alice, &item.id, &by, &Resolution::SetEnd, now);
    assert_eq!(done.await.unwrap().resolution.as_deref(), Some("set_end"));
    assert_eq!(end(&store, &alice, badge).await, Some(END));
    assert_eq!(read(&store, &alice, badge).await, before);
    assert_eq!(node.decisions("review.end").await, 1);

    let last = expire(&store, &alice, at(END - 1)).await.unwrap();
    assert_eq!(last, Pass::Idle);
    let run = ran(expire(&store, &alice, at(END)).await.unwrap());
    assert_eq!(run.retired, 1);
    assert_eq!(read(&store, &alice, badge).await.status, Status::Expired);
    node.shutdown().await;
}

/// D-37: after a no the memory keeps no end, and it is not asked about again
/// even when the worker reads it again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d37_a_no_is_not_asked_again() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let badge = note(&store, &alice, TEXT).await;
    enable(&store, &alice, Worker::Enrich).await;
    ran(enrich(&store, &alice, at(NOW + 120)).await.unwrap());
    let item = asked(&store, &alice).await.unwrap();
    let reviewer = Reviewer::new(&store, &node.ledger, common::grant::grant());
    let (by, now) = (person("alice"), at(NOW + 180));
    let done = reviewer.resolve(&alice, &item.id, &by, &Resolution::NoEnd, now);
    assert_eq!(done.await.unwrap().resolution.as_deref(), Some("no_end"));
    assert_eq!(end(&store, &alice, badge).await, None);

    touch(&store, &alice, NOW + 200).await;
    ran(enrich(&store, &alice, at(NOW + 400)).await.unwrap());
    assert_eq!(asked(&store, &alice).await, None);
    node.shutdown().await;
}

/// D-37: when a memory changes while its question waits, the worker asks again
/// about the memory as it is now.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d37_a_changed_memory_is_asked_about_anew() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let badge = note(&store, &alice, TEXT).await;
    enable(&store, &alice, Worker::Enrich).await;
    ran(enrich(&store, &alice, at(NOW + 120)).await.unwrap());
    let first = asked(&store, &alice).await.unwrap();

    touch(&store, &alice, NOW + 200).await;
    ran(enrich(&store, &alice, at(NOW + 400)).await.unwrap());
    let collected = ReviewQueue::new()
        .collect(&store, &alice, at(NOW + 410))
        .await;
    assert_eq!(collected.unwrap().withdrawn, 0);
    let second = asked(&store, &alice).await.unwrap();
    assert_ne!(first.id, second.id);
    let reviewer = Reviewer::new(&store, &node.ledger, common::grant::grant());
    let (by, now) = (person("alice"), at(NOW + 420));
    let done = reviewer.resolve(&alice, &second.id, &by, &Resolution::SetEnd, now);
    done.await.unwrap();
    assert_eq!(end(&store, &alice, badge).await, Some(END));
    node.shutdown().await;
}

/// D-37: a question about a memory that changed, or got an end, since is no
/// longer answered, and it is withdrawn.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d37_an_answer_counts_only_for_the_memory_as_it_was_shown() {
    let node = node().await;
    let store = node.handle();
    let reviewer = Reviewer::new(&store, &node.ledger, common::grant::grant());
    for (name, touched) in [("alice", true), ("bob", false)] {
        let scope = scope(name);
        let badge = note(&store, &scope, TEXT).await;
        let config = WorkerConfig {
            enabled: true,
            ..WorkerConfig::default()
        };
        CurationRepo::configure(
            &store,
            &scope,
            Worker::Enrich,
            &config,
            &person(name),
            at(NOW),
        )
        .await
        .unwrap();
        ran(enrich(&store, &scope, at(NOW + 120)).await.unwrap());
        let item = asked(&store, &scope).await.unwrap();
        let expected = if touched {
            touch(&store, &scope, NOW + 150).await;
            None
        } else {
            set(&store, &scope, badge, Some(END + 5)).await;
            Some(END + 5)
        };
        let (by, now) = (person(name), at(NOW + 180));
        let done = reviewer.resolve(&scope, &item.id, &by, &Resolution::SetEnd, now);
        assert!(matches!(done.await.unwrap_err(), Error::Conflict(_)));
        assert_eq!(end(&store, &scope, badge).await, expected);
        let collected = ReviewQueue::new().collect(&store, &scope, now).await;
        assert_eq!(collected.unwrap().withdrawn, 1);
        assert_eq!(asked(&store, &scope).await, None);
    }
    node.shutdown().await;
}

/// Every open question of the scope, as its kind and the memory it is about.
async fn questions(store: &StoreHandle, scope: &Scope) -> Vec<ReviewItem> {
    let filter = ReviewFilter {
        state: Some(ReviewState::Open),
        ..ReviewFilter::default()
    };
    let page = ReviewQueue::new()
        .list(store, scope, filter, None, None)
        .await;
    page.unwrap().items
}

/// B-4, D-43: a text that names another kind raises a question about the memory,
/// and nothing about the memory changes. After a no it is not asked again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b4_a_named_kind_is_a_question_and_changes_nothing() {
    let node = node().await;
    let store = node.handle();
    let (alice, bob) = (scope("alice"), scope("bob"));
    let ship = "Decision: we ship on Friday.";
    let named = note(&store, &alice, ship).await;
    note(&store, &alice, "Observation: the door was open.").await;
    note(&store, &alice, "We ship on Friday.").await;
    let promoted = common::promoted("alice", "dec-1");
    add_memory(&store, &alice, ship, Status::Active, promoted, NOW).await;
    note(&store, &bob, ship).await;
    // It corrects an earlier one, whatever its text opens with.
    let correction = note(&store, &alice, "Fact: the door is red.").await;
    let corrects = Statement::with_params(
        "UPDATE memory SET kind = 'correction',
             record = json_set(record, '$.kind', 'correction') WHERE id = ?1",
        vec![Value::from(correction.to_string())],
    );
    store.txn(vec![corrects]).await.unwrap();
    let before = read(&store, &alice, named).await;
    enable(&store, &alice, Worker::Enrich).await;

    ran(enrich(&store, &alice, at(NOW + 120)).await.unwrap());
    let item = asked(&store, &alice).await.unwrap();
    assert_eq!(
        (item.kind, item.subject),
        (ReviewKind::WrongKind, named.to_string())
    );
    assert_eq!(read(&store, &alice, named).await, before);
    assert!(questions(&store, &bob).await.is_empty());

    let reviewer = Reviewer::new(&store, &node.ledger, common::grant::grant());
    let (by, now) = (person("alice"), at(NOW + 180));
    let done = reviewer.resolve(&alice, &item.id, &by, &Resolution::KeepKind, now);
    assert_eq!(done.await.unwrap().resolution.as_deref(), Some("keep_kind"));
    touch(&store, &alice, NOW + 200).await;
    ran(enrich(&store, &alice, at(NOW + 400)).await.unwrap());
    assert_eq!(asked(&store, &alice).await, None);
    node.shutdown().await;
}

/// D-43: one memory can raise both questions. Changing its kind withdraws the
/// one about its end, and the worker asks that anew.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d43_a_memory_may_raise_both_questions() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let both = note(&store, &alice, "Fact: the badge is valid until 2027-03-01.").await;
    enable(&store, &alice, Worker::Enrich).await;
    ran(enrich(&store, &alice, at(NOW + 120)).await.unwrap());
    let mut open = questions(&store, &alice).await;
    open.sort_by_key(|item| item.kind.label());
    let kinds: Vec<_> = open.iter().map(|item| item.kind).collect();
    assert_eq!(kinds, [ReviewKind::StatedEnd, ReviewKind::WrongKind]);

    let reviewer = Reviewer::new(&store, &node.ledger, common::grant::grant());
    let (by, now) = (person("alice"), at(NOW + 180));
    let done = reviewer.resolve(&alice, &open[1].id, &by, &Resolution::SetKind, now);
    done.await.unwrap();
    assert_eq!(read(&store, &alice, both).await.kind.label(), "fact");
    let late = reviewer.resolve(&alice, &open[0].id, &by, &Resolution::SetEnd, now);
    assert!(matches!(late.await.unwrap_err(), Error::Conflict(_)));

    ran(enrich(&store, &alice, at(NOW + 400)).await.unwrap());
    let anew = asked(&store, &alice).await.unwrap();
    assert_eq!(anew.kind, ReviewKind::StatedEnd);
    assert_ne!(anew.id, open[0].id);
    node.shutdown().await;
}
