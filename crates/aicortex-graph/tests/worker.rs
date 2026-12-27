//! The extraction job: retry, dead letter, scheduling, and what preflight
//! reports (spec 017 B-7, AC-2).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier};
use std::time::Duration;

use aicortex_graph::worker::IMPORT_HOLD;
use aicortex_graph::{
    Extraction, ExtractionConfig, ExtractionWorker, Extractor, KnownEntity, PatternExtractor,
    read_scope, schedule,
};
use rahi_store::{RetryPolicy, Statement, Value};
use rahi_types::{Error, UnixSeconds};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b7_a_failing_job_is_retried_then_dead_lettered_and_preflight_counts_it() {
    let node = common::migrated().await;
    let store = node.handle();
    let (scope, scope_id) = common::scope("alice");
    let bad = common::add_corrupt_memory(&store, &scope).await;
    let config = ExtractionConfig {
        retry: RetryPolicy {
            max_attempts: 1,
            base: Duration::from_secs(2),
            cap: Duration::from_secs(2),
        },
        ..ExtractionConfig::standard()
    };
    let report = common::extract_with(&store, &scope_id, bad, PatternExtractor, config).await;
    assert_eq!((report.claimed, report.completed, report.dead), (1, 0, 1));

    let graph = read_scope(&store, &scope_id).await.unwrap();
    assert_eq!(
        graph.dead, 1,
        "the dead letter is visible to preflight (AC-2)"
    );
    assert_eq!(graph.pending, 0);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ac2_preflight_counts_entities_and_edges_per_scope_and_rejected_edges() {
    let node = common::migrated().await;
    let store = node.handle();
    let (alice, alice_id) = common::scope("alice");
    let (bob, bob_id) = common::scope("bob");
    let a = common::add_memory(
        &store,
        &alice,
        "Dana Whitfield --mentors--> Priya Rao. Dana Whitfield works at Acme Corp.",
        1_700_000_000,
    )
    .await;
    common::extract(&store, &alice_id, a).await;
    let empty = read_scope(&store, &bob_id).await.unwrap();
    assert_eq!((empty.entities, empty.edges), (0, 0));
    let _ = bob;

    let graph = read_scope(&store, &alice_id).await.unwrap();
    // The explicit `--predicate-->` form types both ends `concept` unless the
    // scope already knows them, so Dana Whitfield is a concept and a person.
    assert_eq!(
        graph.entities, 4,
        "Dana (concept), Dana (person), Priya Rao, Acme Corp"
    );
    assert_eq!(graph.edges, 1, "only works_at is in the vocabulary");
    assert_eq!(graph.rejected_edges, 1, "mentors was refused and counted");
    assert_eq!(graph.dead, 0);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b7_scheduling_stages_each_missing_extraction_once() {
    let node = common::migrated().await;
    let store = node.handle();
    let (scope, scope_id) = common::scope("alice");
    let m = common::add_memory(
        &store,
        &scope,
        "Dana Whitfield works on Apollo.",
        1_700_000_000,
    )
    .await;
    let now = UnixSeconds::new(1_700_000_050);
    let first = schedule(&store, &scope_id, &PatternExtractor, None, 10, now)
        .await
        .unwrap();
    assert_eq!(first.staged, 1);
    let second = schedule(&store, &scope_id, &PatternExtractor, None, 10, now)
        .await
        .unwrap();
    assert_eq!(
        second.staged, 0,
        "staging is idempotent under the processing key"
    );
    assert_eq!(common::extract(&store, &scope_id, m).await.completed, 1);
    let third = schedule(&store, &scope_id, &PatternExtractor, None, 10, now)
        .await
        .unwrap();
    assert_eq!(
        third.staged, 0,
        "an extracted memory is not scheduled again"
    );
    node.shutdown().await;
}

/// D-18: as many dead letters as one pass stages do not keep the memories after
/// them from their first extraction, nor from one by a newer version.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d18_dead_letters_do_not_hold_up_the_memories_after_them() {
    const LIMIT: u32 = 2;
    let node = common::migrated().await;
    let store = node.handle();
    let (scope, scope_id) = common::scope("alice");
    let mut once = ExtractionConfig::standard();
    once.retry.max_attempts = 1;
    for _ in 0..LIMIT {
        let bad = common::add_corrupt_memory(&store, &scope).await;
        common::extract_with(&store, &scope_id, bad, PatternExtractor, once).await;
    }
    let good = [
        "Dana Whitfield works on Apollo.",
        "Lee Park works on Hermes.",
        "Kim Stone works on Zephyr.",
    ];
    for text in good {
        common::add_memory(&store, &scope, text, 1_700_000_000).await;
    }
    let now = UnixSeconds::new(1_700_000_200);
    let staged = async |extractor: &dyn Extractor| {
        let batch = schedule(&store, &scope_id, extractor, None, LIMIT, now).await;
        batch.unwrap().staged
    };
    assert_eq!(staged(&PatternExtractor).await, 2);
    // What waits still counts, so the queue does not grow past the limit.
    assert_eq!(staged(&PatternExtractor).await, 0);
    let worker = ExtractionWorker::new(PatternExtractor, once, "graph-test-worker").unwrap();
    assert_eq!(worker.drain(&store, now).await.unwrap().completed, 2);
    assert_eq!(staged(&PatternExtractor).await, 1);
    assert_eq!(worker.drain(&store, now).await.unwrap().completed, 1);
    assert_eq!(staged(&PatternExtractor).await, 0);
    let graph = read_scope(&store, &scope_id).await.unwrap();
    assert_eq!((graph.entities, graph.dead), (6, u64::from(LIMIT)));

    // A dead letter of one version says nothing about the next.
    assert_eq!(staged(&common::Versioned(2)).await, LIMIT);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_an_import_stored_waits_until_the_import_is_finished_or_given_up() {
    let node = common::migrated().await;
    let store = node.handle();
    let (alice, id) = common::scope("alice");
    let own = common::add_memory(&store, &alice, "Mine.", 1_700_000_000).await;
    let found = common::add_memory(&store, &alice, "Here before.", 1_700_000_000).await;
    let stored = common::add_memory(&store, &alice, "Imported.", 1_700_000_000).await;
    let (began, now) = (1_700_000_050, UnixSeconds::new(1_700_000_100));
    let mut statements = vec![Statement::with_params(
        "INSERT INTO import_run (scope_id, archive, started_by, started, touched, phase, part,
            line) VALUES (?1, 'a', 'alice', ?2, ?2, 0, 0, 0)",
        vec![
            Value::from(id.as_str()),
            Value::from(UnixSeconds::new(began)),
        ],
    )];
    for (memory, created) in [(found, 0), (stored, 1)] {
        statements.push(Statement::with_params(
            "INSERT INTO import_map (scope_id, archive, kind, original_id, local_id, created,
                marker) VALUES (?1, 'a', 'memories', ?2, ?2, ?3, '')",
            vec![
                Value::from(id.as_str()),
                Value::from(memory.to_string()),
                Value::Integer(created),
            ],
        ));
    }
    store.txn(statements).await.unwrap();

    let first = schedule(&store, &id, &PatternExtractor, None, 10, now)
        .await
        .unwrap();
    assert_eq!(first.staged, 2, "{own} and {found}, not {stored}");
    let later = UnixSeconds::new(began + IMPORT_HOLD);
    let given_up = schedule(&store, &id, &PatternExtractor, None, 10, later)
        .await
        .unwrap();
    assert_eq!(given_up.staged, 1);
    node.shutdown().await;
}

/// A version whose first extraction waits until another one is under way.
#[derive(Clone)]
struct AtOnce {
    version: u32,
    waits: Arc<AtomicBool>,
    other: Arc<Barrier>,
}

impl Extractor for AtOnce {
    fn name(&self) -> &str {
        PatternExtractor::NAME
    }

    fn version(&self) -> u32 {
        self.version
    }

    fn extract(&self, text: &str, known: &[KnownEntity]) -> Result<Extraction, Error> {
        if self.waits.swap(false, Ordering::SeqCst) {
            self.other.wait();
        }
        PatternExtractor.extract(text, known)
    }
}

/// D-14: workers of two versions that meet the same new name at once make one
/// entity of it, and both finish.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn d14_a_new_name_met_twice_at_once_is_one_entity() {
    let node = common::migrated().await;
    let store = node.handle();
    let (scope, scope_id) = common::scope("alice");
    // Each of these takes a read before the commit, so both runs have read all
    // of them before one commits.
    let names = [
        "Ada", "Bea", "Cleo", "Dora", "Edna", "Fay", "Gwen", "Hope", "Iris", "Jane", "Kate",
        "Lena", "Mona", "Nora", "Olga", "Pia", "Rosa", "Sara", "Tess", "Vera",
    ];
    let say = |verb: &str| {
        names
            .map(|name| format!("{name} Whitfield {verb} Apollo."))
            .join(" ")
    };
    let other = Arc::new(Barrier::new(2));
    let mut runs = Vec::new();
    for (version, text) in [(1, say("works on")), (2, say("works at"))] {
        let memory = common::add_memory(&store, &scope, &text, 1_700_000_000).await;
        let extractor = AtOnce {
            version,
            waits: Arc::new(AtomicBool::new(true)),
            other: Arc::clone(&other),
        };
        let (store, scope_id) = (store.clone(), scope_id.clone());
        runs.push(tokio::spawn(async move {
            let config = ExtractionConfig::standard();
            common::extract_with(&store, &scope_id, memory, extractor, config).await
        }));
    }
    for run in runs {
        assert_eq!(run.await.unwrap().completed, 1);
    }
    for name in names {
        let sql = "SELECT COUNT(DISTINCT entity_id) AS count FROM entity_alias
            WHERE scope_id = ?1 AND alias = ?2";
        let params = vec![scope_id.as_str().into(), format!("{name} Whitfield").into()];
        assert_eq!(common::count(&store, sql, params).await, 1, "{name}");
    }
    node.shutdown().await;
}

/// Spec 043 D-14: work given up and put back has its attempts again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spec043_requeued_dead_work_has_its_attempts_again() {
    let node = common::migrated().await;
    let store = node.handle();
    let (scope, scope_id) = common::scope("alice");
    let bad = common::add_corrupt_memory(&store, &scope).await;
    let mut twice = ExtractionConfig::standard();
    twice.retry.max_attempts = 2;
    let first = common::extract_with(&store, &scope_id, bad, PatternExtractor, twice).await;
    assert_eq!((first.failed, first.dead), (1, 0));
    let worker = ExtractionWorker::new(PatternExtractor, twice, "graph-test-worker").unwrap();
    let mut now = 1_700_001_000;
    let mut drain = async || {
        now += 1000;
        let report = worker.drain(&store, UnixSeconds::new(now)).await.unwrap();
        (report.failed, report.dead)
    };
    assert_eq!(drain().await, (0, 1));
    let version = PatternExtractor.version();
    let at = UnixSeconds::new(1_700_000_500);
    let requeued =
        aicortex_store::requeue_dead_letters(&store, scope_id.as_str(), version, None, at).await;
    assert_eq!(requeued.unwrap(), 1);
    assert_eq!(
        drain().await,
        (1, 0),
        "it is tried, and not given up unread"
    );
    assert_eq!(drain().await, (0, 1), "and no more often than before");
    node.shutdown().await;
}
