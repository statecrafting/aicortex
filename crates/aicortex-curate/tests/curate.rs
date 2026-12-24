//! Curation (spec 034). The workers' own tests land with the workers; this
//! part proves the review queue reads the items curation raises.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use aicortex_curate::expire::expire;
use aicortex_curate::worker::Pass;
use aicortex_curate::{Resolution, ReviewFilter, ReviewKind, ReviewQueue, Reviewer};
use aicortex_store::curation_runs::{Admission, CurationRun, CurationState, RunPlan};
use aicortex_store::curation_tables::{Worker, WorkerConfig};
use aicortex_store::{CurationRepo, Lifecycle, ScopeId};
use aicortex_types::{MemoryId, Scope, Status, TrustClass};
use common::{add_memory, count, node, person, scope};
use rahi_store::{Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, UnixSeconds};

const NOW: u64 = 1_800_000_000;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_review_queue_reads_the_kinds_curation_raises() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let (active, assertion) = (Status::Active, TrustClass::Assertion);
    let memory = add_memory(&store, &alice, "an old note", active, assertion, NOW).await;
    let raised = [
        (ReviewKind::NearDuplicate, "group-1".to_owned(), vec![]),
        (ReviewKind::StaleMemory, memory.to_string(), vec![memory]),
        (ReviewKind::HeldRun, "cur-1".to_owned(), vec![]),
    ];
    for (kind, subject, _) in &raised {
        let statement = Statement::with_params(
            "INSERT INTO review_item (item_id, scope_id, kind, subject, created, state)
             VALUES ('rvw-' || ?2, ?1, ?2, ?3, 1, 'open')",
            vec![
                Value::from(&ScopeId::of(&alice)),
                Value::from(kind.label()),
                Value::from(subject.as_str()),
            ],
        );
        store.txn(vec![statement]).await.unwrap();
    }

    let queue = ReviewQueue::new();
    let now = UnixSeconds::new(NOW);
    // Reconciliation owns only the kinds it fills, so it withdraws none.
    assert_eq!(
        queue.collect(&store, &alice, now).await.unwrap().withdrawn,
        0
    );
    let all = ReviewFilter::default();
    let page = queue.list(&store, &alice, all, None, None).await.unwrap();
    assert_eq!(page.items.len(), raised.len());
    for (kind, subject, memories) in raised {
        assert_eq!(kind.label().parse::<ReviewKind>().unwrap(), kind);
        let item = page.items.iter().find(|item| item.kind == kind).unwrap();
        assert_eq!(item.subject, subject);
        assert_eq!(
            queue.evidence(&store, &alice, item).await.unwrap(),
            memories
        );
        let open = queue.open_count(&store, &alice, Some(kind)).await.unwrap();
        assert_eq!(open, 1);
        // No resolution of 023 answers one of these.
        let refused = Reviewer::new(&store, &node.ledger)
            .resolve(
                &alice,
                &item.id,
                &person("alice"),
                &Resolution::Acknowledge,
                now,
            )
            .await;
        assert!(matches!(refused, Err(Error::Validation(_))), "{refused:?}");
    }
    node.shutdown().await;
}

/// `count` memories whose `valid_until` is `until`.
async fn due(store: &StoreHandle, scope: &Scope, count: usize, until: u64) -> Vec<MemoryId> {
    let mut ids = Vec::new();
    let mut txn = TxnBuilder::new();
    for index in 0..count {
        let text = format!("true until {until}, {index}");
        let (active, trust) = (Status::Active, TrustClass::Assertion);
        let id = add_memory(store, scope, &text, active, trust, NOW).await;
        Lifecycle::set_valid_until(&mut txn, scope, id, Some(UnixSeconds::new(until)));
        ids.push(id);
    }
    store.txn(txn.into_statements()).await.unwrap();
    ids
}

async fn enable(store: &StoreHandle, scope: &Scope, worker: Worker) {
    let config = WorkerConfig {
        enabled: true,
        ..WorkerConfig::default()
    };
    let by = person("alice");
    CurationRepo::configure(store, scope, worker, &config, &by, UnixSeconds::new(NOW))
        .await
        .unwrap();
}

async fn memories(store: &StoreHandle, scope: &Scope, status: &str) -> u64 {
    let rows =
        format!("SELECT COUNT(*) AS count FROM memory WHERE scope_id = ?1 AND status = '{status}'");
    let rows = count(store, scope, rows).await;
    let counted = format!(
        "SELECT COALESCE(SUM(count), 0) AS count FROM scope_counter
         WHERE scope_id = ?1 AND status = '{status}'"
    );
    assert_eq!(count(store, scope, counted).await, rows, "{status}");
    u64::try_from(rows).unwrap()
}

fn ran(pass: Pass) -> CurationRun {
    match pass {
        Pass::Ran { run, .. } => *run,
        other => panic!("no run: {other:?}"),
    }
}

/// B-5, B-7, B-8: the worker is off until enabled; then it expires what is
/// due, and records each change, its prior status and the run's Decision.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b5_the_expiry_worker_expires_what_is_due_and_records_it() {
    let node = node().await;
    let store = node.handle();
    let (alice, bob) = (scope("alice"), scope("bob"));
    let now = UnixSeconds::new(NOW);
    let past = due(&store, &alice, 3, NOW - 1).await;
    due(&store, &alice, 2, NOW + 60).await;
    due(&store, &bob, 1, NOW - 1).await;
    assert_eq!(expire(&store, &alice, now).await.unwrap(), Pass::Off);
    enable(&store, &alice, Worker::Expire).await;

    let run = ran(expire(&store, &alice, now).await.unwrap());
    assert_eq!(run.state, CurationState::Completed);
    assert_eq!((run.planned_retirements, run.retired), (3, 3));
    assert_eq!(memories(&store, &alice, "expired").await, 3);
    assert_eq!(memories(&store, &alice, "active").await, 2);
    assert_eq!(memories(&store, &bob, "active").await, 1);
    let actions = CurationRepo::actions(&store, &alice, &run.id, 0)
        .await
        .unwrap();
    for (recorded, id) in actions.iter().zip(&past) {
        assert_eq!(recorded.action.subject, id.to_string());
        assert_eq!(recorded.action.prior, Some(Status::Active.into()));
        assert_eq!(recorded.action.new, Status::Expired.into());
    }
    assert_eq!(actions.len(), 3);
    // One Decision for the run, and a reference to it on each memory.
    assert_eq!(node.decisions("curation.run").await, 1);
    let references = "SELECT COUNT(*) AS count FROM decision_ref
        WHERE scope_id = ?1 AND kind = 'curate'";
    assert_eq!(count(&store, &alice, references).await, 3);
    assert_eq!(expire(&store, &alice, now).await.unwrap(), Pass::Idle);
    node.shutdown().await;
}

/// B-11, D-17: a plan over the valve is held, and while it waits no other plan
/// is made, however many memories fall due. Released, it runs as it was held.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d17_a_held_expiry_waits_and_is_released_as_it_was() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let now = UnixSeconds::new(NOW);
    enable(&store, &alice, Worker::Expire).await;
    due(&store, &alice, 26, NOW - 2).await;
    let Pass::Waiting { plan } = expire(&store, &alice, now).await.unwrap() else {
        panic!("not held");
    };
    due(&store, &alice, 4, NOW - 1).await;
    let again = expire(&store, &alice, now).await.unwrap();
    assert_eq!(again, Pass::Waiting { plan: plan.clone() });
    let items = "SELECT COUNT(*) AS count FROM review_item WHERE scope_id = ?1";
    assert_eq!(count(&store, &alice, items).await, 1);
    assert_eq!(memories(&store, &alice, "active").await, 30);

    CurationRepo::release(&store, &alice, &plan, &person("alice"), now)
        .await
        .unwrap();
    let run = ran(expire(&store, &alice, now).await.unwrap());
    assert_eq!((run.released_plan, run.retired), (Some(plan), 26));
    assert_eq!(memories(&store, &alice, "active").await, 4);
    // What it retired counts, so the rest of the window is used up.
    let next = expire(&store, &alice, now).await.unwrap();
    assert!(matches!(next, Pass::Waiting { .. }), "{next:?}");
    node.shutdown().await;
}

/// B-10, B-13, FR-006: a run the budget cannot pay for retires nothing, and a
/// run another pass left open is ended before a new one is planned.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b10_fr006_a_spent_budget_stops_the_run_and_an_abandoned_run_is_ended() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let now = UnixSeconds::new(NOW);
    enable(&store, &alice, Worker::Expire).await;
    due(&store, &alice, 3, NOW - 1).await;
    CurationRepo::set_budget(&store, &alice, 2, 60)
        .await
        .unwrap();
    let run = ran(expire(&store, &alice, now).await.unwrap());
    assert_eq!((run.state, run.retired), (CurationState::Exhausted, 0));
    assert_eq!(memories(&store, &alice, "active").await, 3);

    let plan = RunPlan {
        worker: Worker::Expire,
        retirements: std::collections::BTreeSet::new(),
        creations: 0,
        partial: false,
        unproven_empty: false,
    };
    let left = CurationRepo::begin(&store, &alice, &plan, now)
        .await
        .unwrap();
    let Admission::Running(left) = left else {
        panic!("not admitted: {left:?}");
    };
    CurationRepo::set_budget(&store, &alice, 100, 60)
        .await
        .unwrap();
    let run = ran(expire(&store, &alice, now).await.unwrap());
    assert_eq!((run.state, run.retired), (CurationState::Completed, 3));
    let left = CurationRepo::run(&store, &alice, &left.id).await.unwrap();
    assert_eq!(left.unwrap().state, CurationState::Failed);
    node.shutdown().await;
}

/// D-17: a held plan one of whose memories is no longer due is withdrawn with
/// its review item, and what is due now is judged afresh.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d17_a_held_plan_that_changed_ends_its_wait() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let now = UnixSeconds::new(NOW);
    enable(&store, &alice, Worker::Expire).await;
    let ids = due(&store, &alice, 26, NOW - 1).await;
    let held = expire(&store, &alice, now).await.unwrap();
    assert!(matches!(held, Pass::Waiting { .. }), "{held:?}");
    let mut txn = TxnBuilder::new();
    Lifecycle::set_valid_until(&mut txn, &alice, ids[0], Some(UnixSeconds::new(NOW + 60)));
    store.txn(txn.into_statements()).await.unwrap();

    // One fewer fits the valve.
    let run = ran(expire(&store, &alice, now).await.unwrap());
    assert_eq!((run.released_plan, run.retired), (None, 25));
    assert_eq!(memories(&store, &alice, "active").await, 1);
    let withdrawn = "SELECT COUNT(*) AS count FROM review_item
        WHERE scope_id = ?1 AND kind = 'held_run' AND state = 'withdrawn'";
    assert_eq!(count(&store, &alice, withdrawn).await, 1);
    let left = "SELECT COUNT(*) AS count FROM curation_held_plan WHERE scope_id = ?1";
    assert_eq!(count(&store, &alice, left).await, 0);
    node.shutdown().await;
}

/// D-16, D-19: a change that must not happen any more aborts as a conflict. A
/// memory no longer due is passed over; a run that was ended stops the pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d19_what_changes_during_a_run_is_not_expired() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let now = UnixSeconds::new(NOW);
    enable(&store, &alice, Worker::Expire).await;
    let ids = due(&store, &alice, 3, NOW - 1).await;
    // The run is planned and open when the memory is given a later end.
    let extended = format!(
        "CREATE TRIGGER extended AFTER INSERT ON curation_run BEGIN
             UPDATE memory SET valid_until = {} WHERE id = '{}'; END",
        NOW + 60,
        ids[1]
    );
    store.txn(vec![Statement::new(extended)]).await.unwrap();
    let run = ran(expire(&store, &alice, now).await.unwrap());
    assert_eq!((run.state, run.retired), (CurationState::Completed, 2));
    assert_eq!(memories(&store, &alice, "active").await, 1);

    // The run is ended by another pass after its first change.
    let ended = "CREATE TRIGGER ended AFTER UPDATE OF retired ON curation_run BEGIN
        UPDATE curation_run SET state = 'failed', finished = 1 WHERE run_id = NEW.run_id; END";
    let drop = "DROP TRIGGER extended";
    store
        .txn(vec![Statement::new(drop), Statement::new(ended)])
        .await
        .unwrap();
    due(&store, &alice, 2, NOW - 2).await;
    let stopped = expire(&store, &alice, now).await;
    assert!(matches!(stopped, Err(Error::Conflict(_))), "{stopped:?}");
    assert_eq!(memories(&store, &alice, "expired").await, 3);
    node.shutdown().await;
}
