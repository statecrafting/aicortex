//! Edges that no memory backs (spec 034 B-11, B-12, FR-009, D-41).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use aicortex_curate::consolidate::consolidate;
use aicortex_curate::edges::{retire_edges, unbacked_sql};
use aicortex_curate::enrich::enrich;
use aicortex_curate::undo::undo;
use aicortex_curate::worker::Pass;
use aicortex_store::curation_runs::{CurationRun, HoldReason};
use aicortex_store::curation_tables::{Worker, WorkerConfig};
use aicortex_store::{CurationRepo, ScopeId};
use aicortex_types::{MemoryId, Scope, Status, TrustClass};
use common::{add_contradiction, add_edge, add_memory, count, edge, embed, node, person, scope};
use rahi_store::{Statement, StoreHandle, Value};
use rahi_types::UnixSeconds;

const NOW: u64 = 1_800_000_000;

fn at(seconds: u64) -> UnixSeconds {
    UnixSeconds::new(seconds)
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

async fn note(store: &StoreHandle, scope: &Scope, text: &str, when: u64) -> MemoryId {
    let (active, trust) = (Status::Active, TrustClass::Assertion);
    add_memory(store, scope, text, active, trust, when).await
}

/// Record that version `version` read `memory` and found nothing.
async fn empty_extraction(store: &StoreHandle, scope: &Scope, memory: MemoryId, version: i64) {
    let row = Statement::with_params(
        "INSERT INTO extraction (scope_id, memory_id, extractor, extractor_version, at)
         VALUES (?1, ?2, 'test', ?3, 1800000000)",
        vec![
            Value::from(&ScopeId::of(scope)),
            Value::from(memory.to_string()),
            Value::Integer(version),
        ],
    );
    store.txn(vec![row]).await.unwrap();
}

/// The memory is superseded, as far as an edge can tell.
async fn supersede(store: &StoreHandle, memory: MemoryId) {
    let row = Statement::with_params(
        "UPDATE memory SET status = 'superseded' WHERE id = ?1",
        vec![Value::from(memory.to_string())],
    );
    store.txn(vec![row]).await.unwrap();
}

async fn status(store: &StoreHandle, scope: &Scope, id: &str) -> String {
    edge(store, scope, id).await.status
}

fn ran(pass: Pass) -> CurationRun {
    let Pass::Ran { run, .. } = pass else {
        panic!("the pass ran: {pass:?}");
    };
    *run
}

/// FR-009: an extraction that found nothing in a memory that is still there is
/// no proof, so the plan is held. Once the memory is superseded it is retired.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr009_an_empty_re_run_is_held_until_the_memory_is_superseded() {
    let node = node().await;
    let store = node.handle();
    let (alice, bob) = (scope("alice"), scope("bob"));
    let source = note(&store, &alice, "Alice works on Apollo.", NOW - 90).await;
    add_edge(&store, &alice, "e-1", "apollo", 5, None, source).await;
    let theirs = note(&store, &bob, "Alice works on Apollo.", NOW - 90).await;
    add_edge(&store, &bob, "e-bob", "apollo", 5, None, theirs).await;
    supersede(&store, theirs).await;
    let now = at(NOW);

    assert_eq!(retire_edges(&store, &alice, now).await.unwrap(), Pass::Off);
    enable(&store, &alice, Worker::Enrich).await;
    empty_extraction(&store, &alice, source, 1).await;
    assert_eq!(retire_edges(&store, &alice, now).await.unwrap(), Pass::Idle);

    empty_extraction(&store, &alice, source, 2).await;
    let first = retire_edges(&store, &alice, now).await.unwrap();
    let Pass::Waiting { plan } = &first else {
        panic!("held: {first:?}");
    };
    let held = CurationRepo::run(&store, &alice, plan).await.unwrap();
    assert_eq!(held.unwrap().hold_reason, Some(HoldReason::EmptyResult));
    assert_eq!(status(&store, &alice, "e-1").await, "active");
    // The questions about dates are asked meanwhile, and leave the plan alone.
    let later = at(NOW + 60);
    ran(enrich(&store, &alice, later).await.unwrap());
    assert_eq!(retire_edges(&store, &alice, later).await.unwrap(), first);

    supersede(&store, source).await;
    let run = ran(retire_edges(&store, &alice, later).await.unwrap());
    assert_eq!((run.retired, run.created), (1, 0));
    assert_eq!(status(&store, &alice, "e-1").await, "superseded");
    assert_eq!(status(&store, &bob, "e-bob").await, "active");
    let open = "SELECT COUNT(*) AS count FROM review_item WHERE scope_id = ?1 AND state = 'open'";
    assert_eq!(count(&store, &alice, open).await, 0);
    node.shutdown().await;
}

/// B-12, D-41: the owner's release retires what was held, and an undo of that
/// run brings it back for good.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d41_a_release_retires_and_an_undo_brings_back() {
    let node = node().await;
    let store = node.handle();
    let (alice, owner) = (scope("alice"), person("alice"));
    let source = note(&store, &alice, "Alice works on Apollo.", NOW - 90).await;
    add_edge(&store, &alice, "e-1", "apollo", 5, None, source).await;
    enable(&store, &alice, Worker::Enrich).await;
    empty_extraction(&store, &alice, source, 2).await;
    let Pass::Waiting { plan } = retire_edges(&store, &alice, at(NOW)).await.unwrap() else {
        panic!("held");
    };
    CurationRepo::release(&store, &alice, &plan, &owner, at(NOW))
        .await
        .unwrap();
    let run = ran(retire_edges(&store, &alice, at(NOW)).await.unwrap());
    assert_eq!((run.released_plan, run.retired), (Some(plan), 1));
    assert_eq!(status(&store, &alice, "e-1").await, "superseded");
    assert_eq!(node.decisions("curation.run").await, 1);

    for restored in [1, 0] {
        let done = undo(&store, &alice, &run.id, &owner, at(NOW + 60)).await;
        let done = done.unwrap();
        assert_eq!((done.restored, done.left), (restored, vec![]));
    }
    assert_eq!(status(&store, &alice, "e-1").await, "active");
    let again = retire_edges(&store, &alice, at(NOW + 120)).await;
    assert_eq!(again.unwrap(), Pass::Idle);
    node.shutdown().await;
}

/// D-41: what the owner released stays retired when a later merge of its memory
/// is undone, unless that memory still backs it. An edge that went without the
/// owner's word comes back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d41_an_undone_merge_does_not_undo_a_release() {
    let node = node().await;
    let store = node.handle();
    let (alice, owner) = (scope("alice"), person("alice"));
    let text = "Alice works on Apollo.";
    let earlier = note(&store, &alice, text, NOW - 90).await;
    let later = note(&store, &alice, text, NOW - 80).await;
    let gone = note(&store, &alice, "Alice is on Gemini.", NOW - 70).await;
    for id in [earlier, later] {
        embed(&store, &alice, id, [1.0, 0.0], NOW - 70).await;
    }
    enable(&store, &alice, Worker::Consolidate).await;
    enable(&store, &alice, Worker::Enrich).await;
    // The later memory was read again and nothing was found in it.
    add_edge(&store, &alice, "e-empty", "apollo", 5, None, later).await;
    empty_extraction(&store, &alice, later, 2).await;
    let Pass::Waiting { plan } = retire_edges(&store, &alice, at(NOW)).await.unwrap() else {
        panic!("held");
    };
    CurationRepo::release(&store, &alice, &plan, &owner, at(NOW))
        .await
        .unwrap();
    ran(retire_edges(&store, &alice, at(NOW)).await.unwrap());
    // This one is retired only once both of its sources are gone.
    add_edge(&store, &alice, "e-gone", "gemini", 5, None, gone).await;
    let second = Statement::with_params(
        "INSERT INTO edge_source (scope_id, edge_id, memory_id) VALUES (?1, 'e-gone', ?2)",
        vec![
            Value::from(&ScopeId::of(&alice)),
            Value::from(later.to_string()),
        ],
    );
    store.txn(vec![second]).await.unwrap();
    supersede(&store, gone).await;

    let merge = ran(consolidate(&store, &alice, at(NOW + 1)).await.unwrap());
    assert_eq!(merge.retired, 1);
    let run = ran(retire_edges(&store, &alice, at(NOW + 2)).await.unwrap());
    assert_eq!((run.released_plan, run.retired), (None, 1));
    undo(&store, &alice, &merge.id, &owner, at(NOW + 60))
        .await
        .unwrap();
    assert_eq!(status(&store, &alice, "e-empty").await, "superseded");
    assert_eq!(status(&store, &alice, "e-gone").await, "active");
    node.shutdown().await;
}

/// D-41: an edge that another memory backs, or that a person has yet to decide
/// on, stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d41_what_is_backed_or_contradicted_stays() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let gone = note(&store, &alice, "Alice works on Apollo.", NOW - 90).await;
    let kept = note(&store, &alice, "Alice is on Apollo.", NOW - 80).await;
    for (id, literal) in [("e-1", "apollo"), ("e-2", "gemini"), ("e-3", "vostok")] {
        add_edge(&store, &alice, id, literal, 5, None, gone).await;
    }
    let second = Statement::with_params(
        "INSERT INTO edge_source (scope_id, edge_id, memory_id) VALUES (?1, 'e-1', ?2)",
        vec![
            Value::from(&ScopeId::of(&alice)),
            Value::from(kept.to_string()),
        ],
    );
    store.txn(vec![second]).await.unwrap();
    add_contradiction(&store, &alice, "e-2", "e-1").await;
    supersede(&store, gone).await;
    enable(&store, &alice, Worker::Enrich).await;

    let run = ran(retire_edges(&store, &alice, at(NOW)).await.unwrap());
    assert_eq!(run.retired, 1);
    for (id, expected) in [("e-1", "active"), ("e-2", "active"), ("e-3", "superseded")] {
        assert_eq!(status(&store, &alice, id).await, expected, "{id}");
    }
    node.shutdown().await;
}

/// B-7, D-41: a memory that an undo brings back has its edges again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d41_a_restored_memory_has_its_edges_again() {
    let node = node().await;
    let store = node.handle();
    let (alice, owner) = (scope("alice"), person("alice"));
    let text = "Alice works on Apollo.";
    let earlier = note(&store, &alice, text, NOW - 90).await;
    let later = note(&store, &alice, text, NOW - 80).await;
    for id in [earlier, later] {
        embed(&store, &alice, id, [1.0, 0.0], NOW - 70).await;
    }
    add_edge(&store, &alice, "e-1", "apollo", 5, None, later).await;
    enable(&store, &alice, Worker::Consolidate).await;
    enable(&store, &alice, Worker::Enrich).await;
    let merge = ran(consolidate(&store, &alice, at(NOW)).await.unwrap());
    assert_eq!(merge.retired, 1);
    ran(retire_edges(&store, &alice, at(NOW + 1)).await.unwrap());
    assert_eq!(status(&store, &alice, "e-1").await, "superseded");

    let done = undo(&store, &alice, &merge.id, &owner, at(NOW + 60)).await;
    assert_eq!(done.unwrap().restored, 1);
    assert_eq!(status(&store, &alice, "e-1").await, "active");
    node.shutdown().await;
}

#[derive(serde::Deserialize)]
struct Step {
    detail: String,
}

/// D-41: the pass goes from an edge to its sources, never over every memory of
/// the scope for each edge, or its time grows with the square of the scope.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d41_the_pass_reads_a_memory_by_its_id() {
    let node = node().await;
    let store = node.handle();
    let steps: Vec<Step> = store
        .query_consistent(
            format!("EXPLAIN QUERY PLAN {}", unbacked_sql()),
            vec![
                Value::from(&ScopeId::of(&scope("alice"))),
                Value::Integer(100),
            ],
        )
        .await
        .unwrap();
    let reads: Vec<&str> = steps
        .iter()
        .map(|step| step.detail.as_str())
        .filter(|detail| detail.contains(" m "))
        .collect();
    assert_eq!(reads.len(), 3, "{reads:?}");
    for read in reads {
        assert!(
            read.starts_with("SEARCH m ") && read.ends_with("(id=?)"),
            "{read}"
        );
    }
    node.shutdown().await;
}
