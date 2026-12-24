//! The marker that tells a re-embedding pass's work from a capture's
//! (spec 049 B-8). The worker that will write and read it is not involved.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::time::Duration;

use aicortex_store::{
    ActiveEmbedding, EMBEDDING_NAMESPACE, Lifecycle, ScopeId, embedding_processor, is_pass_work,
    stage_active_embedding, stage_pass_marker, stage_pass_marker_removal,
};
use aicortex_types::MemoryId;
use rahi_store::{Claim, FailureDetail, RetryPolicy, StoreHandle, TxnBuilder, Value, Work};
use rahi_types::{Error, UnixSeconds};

fn at(seconds: u64) -> UnixSeconds {
    UnixSeconds::new(1_700_000_000 + seconds)
}

fn model(revision: u32) -> ActiveEmbedding {
    ActiveEmbedding {
        model_id: "test-local".to_owned(),
        revision,
    }
}

/// What a pass will commit for one memory: the marker, then the work.
async fn pass(store: &StoreHandle, scope: &str, memory: MemoryId, revision: u32) {
    let mut txn = TxnBuilder::new();
    stage_pass_marker(&mut txn, scope, memory, &model(revision)).unwrap();
    stage_active_embedding(&mut txn, scope, memory, &model(revision), at(1)).unwrap();
    store.txn(txn.into_statements()).await.unwrap();
}

/// A capture as it ships, which stages its own work.
async fn capture(store: &StoreHandle, text: &str) -> (String, MemoryId) {
    let scope = common::scope("alice");
    let memory = common::memory(&scope, text, 1_700_000_000);
    let mut txn = TxnBuilder::new();
    let captured = Lifecycle::new()
        .capture(
            store,
            &mut txn,
            &common::admit(&memory),
            &common::work(&memory),
        )
        .await
        .unwrap();
    store.txn(txn.into_statements()).await.unwrap();
    (ScopeId::of(&scope).as_str().to_owned(), captured.id())
}

async fn claim(store: &StoreHandle, revision: u32, now: UnixSeconds) -> Claim {
    Work::next(
        store,
        EMBEDDING_NAMESPACE,
        &embedding_processor(revision),
        "worker",
        Duration::from_secs(60),
        now,
        1,
    )
    .await
    .unwrap()
    .pop()
    .expect("there is work to claim")
}

async fn queued(node: &common::Node, scope: &str, revision: u32) -> u64 {
    common::count(
        node,
        "SELECT COUNT(*) AS count FROM rahi_processing WHERE tenant = ?1 AND revision = ?2",
        vec![Value::from(scope), Value::Integer(i64::from(revision))],
    )
    .await
}

fn failure(txn: &mut TxnBuilder, claim: &Claim, max_attempts: u32, now: UnixSeconds) {
    let detail = FailureDetail {
        class: "test".to_owned(),
        detail: None,
    };
    let policy = RetryPolicy {
        max_attempts,
        base: Duration::from_secs(1),
        cap: Duration::from_secs(60),
    };
    Work::fail(txn, claim, &detail, &policy, now).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b8_a_pass_marks_the_work_it_stages_and_no_other() {
    let node = common::node().await;
    let store = node.handle();
    let (scope, memory) = capture(&store, "captured under revision one").await;
    assert_eq!(queued(&node, &scope, 1).await, 1);

    // The capture's own work is not marked, by a pass or otherwise.
    pass(&store, &scope, memory, 1).await;
    assert_eq!(queued(&node, &scope, 1).await, 1);
    assert!(!is_pass_work(&store, &scope, memory, 1).await.unwrap());

    // Under the next revision the memory has no work, so the pass's is
    // marked, and repeating the pass changes nothing.
    common::activate_model(&store, "test-local", 2).await;
    for _ in 0..2 {
        pass(&store, &scope, memory, 2).await;
        assert_eq!(queued(&node, &scope, 2).await, 1);
        assert!(is_pass_work(&store, &scope, memory, 2).await.unwrap());
    }

    // The marker is of one scope, one revision and one memory.
    let (_, later) = capture(&store, "captured while the pass is pending").await;
    pass(&store, &scope, later, 2).await;
    assert!(!is_pass_work(&store, &scope, later, 2).await.unwrap());
    assert!(!is_pass_work(&store, &scope, memory, 1).await.unwrap());
    assert!(!is_pass_work(&store, "other", memory, 2).await.unwrap());
    node.shutdown().await;
}

/// D-14: the memory is wanted again, so its pending work is no longer the
/// pass's to hold.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b8_a_capture_that_merges_removes_the_marker() {
    let node = common::node().await;
    let store = node.handle();
    let (scope, memory) = capture(&store, "said twice").await;
    let (_, other) = capture(&store, "said once").await;
    common::activate_model(&store, "test-local", 2).await;
    pass(&store, &scope, memory, 2).await;
    pass(&store, &scope, other, 2).await;

    assert_eq!(capture(&store, "said twice").await.1, memory);
    assert!(!is_pass_work(&store, &scope, memory, 2).await.unwrap());
    assert!(is_pass_work(&store, &scope, other, 2).await.unwrap());
    // Its work is still there, once.
    assert_eq!(queued(&node, &scope, 2).await, 2);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b8_the_mark_is_judged_where_it_stands_in_the_transaction() {
    let node = common::node().await;
    let store = node.handle();
    let memory = MemoryId::now_v7();

    // After the work, the mark sees that work's own row and writes nothing.
    let mut late = TxnBuilder::new();
    stage_active_embedding(&mut late, "scope-a", memory, &model(1), at(1)).unwrap();
    stage_pass_marker(&mut late, "scope-a", memory, &model(1)).unwrap();
    store.txn(late.into_statements()).await.unwrap();
    assert!(!is_pass_work(&store, "scope-a", memory, 1).await.unwrap());

    // Before the work it holds.
    pass(&store, "scope-b", memory, 1).await;
    assert!(is_pass_work(&store, "scope-b", memory, 1).await.unwrap());

    // Work that is refused leaves no marker: revision 2 is not active.
    let mut refused = TxnBuilder::new();
    stage_pass_marker(&mut refused, "scope-c", memory, &model(2)).unwrap();
    stage_active_embedding(&mut refused, "scope-c", memory, &model(2), at(1)).unwrap();
    store
        .txn(refused.into_statements())
        .await
        .expect_err("the revision is not active");
    assert!(!is_pass_work(&store, "scope-c", memory, 2).await.unwrap());
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b8_a_marker_ends_with_its_work() {
    let node = common::node().await;
    let store = node.handle();
    let scope = "scope-a";
    let done = MemoryId::now_v7();
    pass(&store, scope, done, 1).await;

    // A claim that was reclaimed completes nothing and removes nothing.
    let stale = claim(&store, 1, at(2)).await;
    let current = claim(&store, 1, at(100)).await;
    let complete = |claim: &Claim, now| {
        let mut txn = TxnBuilder::new();
        Work::complete(&mut txn, claim, now);
        stage_pass_marker_removal(&mut txn, scope, done, 1);
        txn.into_statements()
    };
    let error = store.txn(complete(&stale, at(101))).await.unwrap_err();
    assert!(matches!(error, Error::Conflict(_)), "{error}");
    assert!(is_pass_work(&store, scope, done, 1).await.unwrap());

    store.txn(complete(&current, at(101))).await.unwrap();
    assert!(!is_pass_work(&store, scope, done, 1).await.unwrap());
    // Finished work is still a queue row, so a later pass marks nothing.
    pass(&store, scope, done, 1).await;
    assert!(!is_pass_work(&store, scope, done, 1).await.unwrap());

    // A retry keeps the marker. Ending as dead removes it, and work put back
    // afterwards is ordinary.
    let dead = MemoryId::now_v7();
    pass(&store, scope, dead, 1).await;
    let first = claim(&store, 1, at(200)).await;
    let mut retry = TxnBuilder::new();
    failure(&mut retry, &first, 2, at(201));
    store.txn(retry.into_statements()).await.unwrap();
    assert!(is_pass_work(&store, scope, dead, 1).await.unwrap());

    let last = claim(&store, 1, at(100_000)).await;
    let mut end = TxnBuilder::new();
    failure(&mut end, &last, 2, at(100_001));
    stage_pass_marker_removal(&mut end, scope, dead, 1);
    store.txn(end.into_statements()).await.unwrap();
    assert!(!is_pass_work(&store, scope, dead, 1).await.unwrap());

    let mut back = TxnBuilder::new();
    Work::requeue(&mut back, &last.key, at(100_002));
    store.txn(back.into_statements()).await.unwrap();
    pass(&store, scope, dead, 1).await;
    assert!(!is_pass_work(&store, scope, dead, 1).await.unwrap());
    node.shutdown().await;
}
