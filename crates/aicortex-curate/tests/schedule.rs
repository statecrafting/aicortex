//! The schedule (spec 034 B-1, B-8, B-10, B-11, D-40).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use aicortex_api::Events;
use aicortex_api::events::{ApiEvent, RunCounts};
use aicortex_curate::schedule::{EXHAUSTED_REST_SECS, Round, Scheduler};
use aicortex_store::curation_tables::{Valve, Worker, WorkerConfig};
use aicortex_store::{CurationRepo, Lifecycle, MemoryRepo, ScopeId};
use aicortex_types::{MemoryId, Scope, Status, TrustClass};
use common::{add_edge, add_memory, edge, node, person, scope};
use rahi_store::{Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::UnixSeconds;

const NOW: u64 = 1_800_000_000;

fn at(seconds: u64) -> UnixSeconds {
    UnixSeconds::new(seconds)
}

/// A memory of `scope` whose end has passed.
async fn due(store: &StoreHandle, scope: &Scope, text: &str) -> MemoryId {
    let (active, trust) = (Status::Active, TrustClass::Assertion);
    let id = add_memory(store, scope, text, active, trust, NOW - 100).await;
    let mut txn = TxnBuilder::new();
    Lifecycle::set_valid_until(&mut txn, scope, id, Some(at(NOW - 50)));
    store.txn(txn.into_statements()).await.unwrap();
    id
}

async fn enable(store: &StoreHandle, name: &str, valve: Valve) {
    enable_worker(store, name, Worker::Expire, valve).await;
}

async fn enable_worker(store: &StoreHandle, name: &str, worker: Worker, valve: Valve) {
    let config = WorkerConfig {
        enabled: true,
        valve,
        ..WorkerConfig::default()
    };
    let (scope, by) = (scope(name), person(name));
    CurationRepo::configure(store, &scope, worker, &config, &by, at(NOW))
        .await
        .unwrap();
}

async fn status(store: &StoreHandle, scope: &Scope, id: MemoryId) -> Status {
    let found = MemoryRepo::new().get(store, scope, id).await;
    found.unwrap().unwrap().status
}

fn drain(bus: &mut tokio::sync::broadcast::Receiver<ApiEvent>) -> Vec<ApiEvent> {
    std::iter::from_fn(|| bus.try_recv().ok()).collect()
}

/// B-1, B-8: a round runs the workers of each scope that enabled one and of no
/// other, and tells the owner what a run did.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b1_a_round_runs_what_is_enabled_and_reports_its_counts() {
    let node = node().await;
    let store = node.handle();
    let (alice, bob) = (scope("alice"), scope("bob"));
    let mine = due(&store, &alice, "The pass is green.").await;
    let theirs = due(&store, &bob, "The pass is blue.").await;
    let events = Events::new();
    let mut bus = events.subscribe();
    let mut schedule = Scheduler::new(events);

    let clock = || at(NOW);
    assert_eq!(
        schedule.round(&store, clock).await.unwrap(),
        Round::default()
    );
    enable(&store, "alice", Valve::default()).await;
    let round = schedule.round(&store, clock).await.unwrap();
    assert_eq!((round.ran, round.failed, round.more), (1, 0, false));
    assert_eq!(status(&store, &alice, mine).await, Status::Expired);
    assert_eq!(status(&store, &bob, theirs).await, Status::Active);
    let heard = drain(&mut bus);
    assert_eq!(heard.len(), 1, "{heard:?}");
    assert_eq!((heard[0].name, &heard[0].owner), ("curation", &alice.owner));
    assert_eq!(heard[0].data.state, "completed");
    let counts = RunCounts {
        created: 0,
        retired: 1,
    };
    assert_eq!(heard[0].data.counts, Some(counts));

    assert_eq!(
        schedule.round(&store, clock).await.unwrap(),
        Round::default()
    );
    assert!(drain(&mut bus).is_empty());
    node.shutdown().await;
}

/// D-40, D-41: the edges of a memory that a round expires go in the same round.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d40_a_round_retires_the_edges_of_what_it_expired() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let mine = due(&store, &alice, "The pass is green.").await;
    add_edge(&store, &alice, "e-1", "apollo", 5, None, mine).await;
    enable(&store, "alice", Valve::default()).await;
    enable_worker(&store, "alice", Worker::Enrich, Valve::default()).await;
    let mut schedule = Scheduler::new(Events::new());
    let round = schedule.round(&store, || at(NOW)).await.unwrap();
    assert_eq!(round.failed, 0);
    assert_eq!(status(&store, &alice, mine).await, Status::Expired);
    assert_eq!(edge(&store, &alice, "e-1").await.status, "superseded");
    node.shutdown().await;
}

/// B-11: a held plan is told once, not at every round, and holds nothing in
/// another scope.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b11_a_held_plan_is_told_once() {
    let node = node().await;
    let store = node.handle();
    let (alice, bob) = (scope("alice"), scope("bob"));
    let mine = due(&store, &alice, "The pass is green.").await;
    let theirs = due(&store, &bob, "The pass is blue.").await;
    let shut = Valve {
        retirement_limit: 0,
        ..Valve::default()
    };
    enable(&store, "alice", shut).await;
    enable(&store, "bob", Valve::default()).await;
    let events = Events::new();
    let mut bus = events.subscribe();
    let mut schedule = Scheduler::new(events);

    for _ in 0..3 {
        schedule.round(&store, || at(NOW)).await.unwrap();
    }
    let heard = drain(&mut bus);
    let held = |event: &&ApiEvent| event.data.state == "held";
    let held: Vec<_> = heard.iter().filter(held).collect();
    assert_eq!((held.len(), heard.len()), (1, 2), "{heard:?}");
    assert_eq!((&held[0].owner, held[0].data.counts), (&alice.owner, None));
    assert_eq!(status(&store, &alice, mine).await, Status::Active);
    assert_eq!(status(&store, &bob, theirs).await, Status::Expired);
    node.shutdown().await;
}

/// B-11: a round in which the pass fails does not make the next one tell the
/// same plan again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b11_a_failed_round_does_not_tell_a_held_plan_again() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    due(&store, &alice, "The pass is green.").await;
    let shut = Valve {
        retirement_limit: 0,
        ..Valve::default()
    };
    enable(&store, "alice", shut).await;
    let events = Events::new();
    let mut bus = events.subscribe();
    let mut schedule = Scheduler::new(events);

    // What is no JSON cannot be read, so the pass fails.
    for (thresholds, failed) in [("{}", false), ("{", true), ("{}", false)] {
        let mut txn = TxnBuilder::new();
        txn.push(Statement::with_params(
            "UPDATE curation_worker SET thresholds = ?1 WHERE scope_id = ?2",
            vec![Value::from(thresholds), Value::from(&ScopeId::of(&alice))],
        ));
        store.txn(txn.into_statements()).await.unwrap();
        let round = schedule.round(&store, || at(NOW)).await.unwrap();
        assert_eq!(round.failed > 0, failed);
    }
    let states: Vec<_> = drain(&mut bus).into_iter().map(|e| e.data.state).collect();
    assert_eq!(states, ["held"]);
    node.shutdown().await;
}

/// B-10: a worker whose scope has spent its budget says so and rests, rather
/// than recording a run at every round. It goes on when it may.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b10_a_worker_without_budget_rests() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let mine = due(&store, &alice, "The pass is green.").await;
    enable(&store, "alice", Valve::default()).await;
    let budget = |units| CurationRepo::set_budget(&store, &alice, units, 86_400);
    budget(0).await.unwrap();
    let events = Events::new();
    let mut bus = events.subscribe();
    let mut schedule = Scheduler::new(events);

    for seconds in [0, 60, 120] {
        schedule.round(&store, || at(NOW + seconds)).await.unwrap();
    }
    let states: Vec<_> = drain(&mut bus).into_iter().map(|e| e.data.state).collect();
    assert_eq!(states, ["exhausted"]);
    let runs = CurationRepo::latest_runs(&store, &alice, 10).await.unwrap();
    assert_eq!(runs.len(), 1);

    budget(100).await.unwrap();
    let later = NOW + EXHAUSTED_REST_SECS;
    schedule.round(&store, || at(later)).await.unwrap();
    assert_eq!(status(&store, &alice, mine).await, Status::Expired);
    node.shutdown().await;
}
