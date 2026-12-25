//! Working notes in the store (spec 035 B-5, B-6, B-8, FR-003, FR-004).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use aicortex_store::working_repo::{MAX_NOTES, MAX_SECS, WorkingRepo as Notes};
use aicortex_store::{Authority, Eraser, Lifecycle, ScopeId};
use aicortex_types::{Scope, WorkKey};
use rahi_store::{Statement, TxnBuilder, Value};
use rahi_types::{Error, UnixSeconds};

const NOW: u64 = 1_800_000_000;

fn at(seconds: u64) -> UnixSeconds {
    UnixSeconds::new(seconds)
}

fn working(owner: &str) -> Scope {
    Scope::working(common::sub(owner), WorkKey::new("release 7").unwrap())
}

async fn post(
    node: &common::Node,
    scope: &Scope,
    text: &str,
    secs: u32,
    when: u64,
) -> Result<bool, Error> {
    let verdict = common::verdict(&common::memory(scope, text, when));
    let admitted = verdict.admitted().expect("the gate admits it");
    Notes::post(&node.handle(), TxnBuilder::new(), admitted, secs, at(when)).await
}

async fn texts(node: &common::Node, scope: &Scope, when: u64) -> Vec<String> {
    let notes = Notes::live(&node.handle(), scope, at(when)).await.unwrap();
    notes
        .into_iter()
        .map(|note| note.memory.body.text)
        .collect()
}

async fn rows(node: &common::Node, table: &str) -> u64 {
    common::count(
        node,
        &format!("SELECT COUNT(*) AS count FROM {table}"),
        vec![],
    )
    .await
}

/// FR-003, FR-004, B-6: a note is read in its own scope until it expires, then
/// removed, and nothing of it was ever a memory or work to embed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr003_a_note_expires_and_was_never_a_memory() {
    let node = common::node().await;
    let (alice, bob) = (working("alice"), working("bob"));
    assert!(
        post(&node, &alice, "taking the tests", 60, NOW)
            .await
            .unwrap()
    );
    assert!(
        post(&node, &alice, "tests are done", 600, NOW + 1)
            .await
            .unwrap()
    );
    assert!(
        post(&node, &bob, "another person's work", 60, NOW)
            .await
            .unwrap()
    );
    let both = ["tests are done", "taking the tests"];
    assert_eq!(texts(&node, &alice, NOW + 59).await, both);
    assert_eq!(texts(&node, &alice, NOW + 60).await, both[..1]);
    assert!(
        texts(&node, &common::scope("alice"), NOW + 1)
            .await
            .is_empty()
    );
    for table in ["memory", "provenance", "rahi_processing", "scope"] {
        assert_eq!(rows(&node, table).await, 0, "{table}");
    }

    assert_eq!(Notes::purge(&node.handle(), at(NOW + 59)).await.unwrap(), 0);
    assert_eq!(Notes::purge(&node.handle(), at(NOW + 60)).await.unwrap(), 2);
    assert_eq!(rows(&node, "working_memory").await, 1);

    let left = Notes::live(&node.handle(), &alice, at(NOW + 60))
        .await
        .unwrap();
    let id = left[0].memory.id;
    assert_eq!(left[0].expires, at(NOW + 601));
    assert!(!Notes::remove(&node.handle(), &bob, id).await.unwrap());
    assert!(Notes::remove(&node.handle(), &alice, id).await.unwrap());
    assert!(!Notes::remove(&node.handle(), &alice, id).await.unwrap());
    assert_eq!(rows(&node, "working_memory").await, 0);
    node.shutdown().await;
}

/// B-6: neither kind of scope takes the other's records.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b6_a_note_and_a_memory_do_not_trade_places() {
    let node = common::node().await;
    let personal = common::scope("alice");
    let refused = post(&node, &personal, "a note", 60, NOW).await;
    assert!(matches!(refused, Err(Error::Validation(_))), "{refused:?}");

    let memory = common::memory(&working("alice"), "a memory", NOW);
    let verdict = common::verdict(&memory);
    let mut txn = TxnBuilder::new();
    let work = common::work(&memory);
    let refused = Lifecycle::new()
        .capture(&node.handle(), &mut txn, verdict.admitted().unwrap(), &work)
        .await;
    assert!(matches!(refused, Err(Error::Validation(_))), "{refused:?}");
    assert_eq!(rows(&node, "working_memory").await, 0);
    node.shutdown().await;
}

/// B-5, B-8: a note lives a day at the most, and a scope holds so many.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b8_the_life_and_the_number_of_notes_are_bounded() {
    let node = common::node().await;
    let alice = working("alice");
    for secs in [0, MAX_SECS + 1] {
        let refused = post(&node, &alice, "a note", secs, NOW).await;
        assert!(matches!(refused, Err(Error::Validation(_))), "{refused:?}");
    }
    assert!(
        post(&node, &alice, "the first", MAX_SECS, NOW)
            .await
            .unwrap()
    );
    let fill = "INSERT INTO working_memory (scope_id, note_id, document, posted, expires)
        WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?2)
        SELECT ?1, 'filler ' || i, '{}', ?3, ?3 + 60 FROM n";
    let with = vec![
        Value::from(&ScopeId::of(&alice)),
        Value::from(MAX_NOTES - 1),
        Value::Integer(i64::try_from(NOW).unwrap()),
    ];
    let fill = vec![Statement::with_params(fill, with)];
    node.handle().txn(fill).await.unwrap();
    assert!(!post(&node, &alice, "one more", 60, NOW + 1).await.unwrap());
    assert!(
        post(&node, &working("bob"), "one more", 60, NOW + 1)
            .await
            .unwrap()
    );
    assert!(post(&node, &alice, "one more", 60, NOW + 60).await.unwrap());
    node.shutdown().await;
}

/// 014 B-9: erasing a working scope takes its notes at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b9_erasing_a_scope_removes_its_notes() {
    let node = common::node().await;
    let (alice, bob) = (working("alice"), working("bob"));
    for scope in [&alice, &bob] {
        assert!(post(&node, scope, "a note", 600, NOW).await.unwrap());
    }
    let authority = Authority::of(common::sub("alice"));
    Eraser::new()
        .erase_scope(
            &node.handle(),
            &node.ledger,
            &alice,
            &authority,
            100,
            at(NOW + 1),
        )
        .await
        .unwrap();
    assert!(texts(&node, &alice, NOW + 1).await.is_empty());
    assert_eq!(texts(&node, &bob, NOW + 1).await, ["a note"]);
    node.shutdown().await;
}
