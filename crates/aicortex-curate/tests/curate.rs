//! Curation (spec 034). The workers' own tests land with the workers; this
//! part proves the review queue reads the items curation raises.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use aicortex_curate::atomize::atomize;
use aicortex_curate::expire::expire;
use aicortex_curate::stale::flag_stale;
use aicortex_curate::worker::Pass;
use aicortex_curate::{
    Resolution, ReviewFilter, ReviewItem, ReviewKind, ReviewQueue, ReviewState, Reviewer,
};
use aicortex_store::curation_runs::{Admission, CurationRun, CurationState, RunPlan};
use aicortex_store::curation_tables::{Worker, WorkerConfig};
use aicortex_store::{CurationRepo, Lifecycle, MemoryRepo, ScopeId};
use aicortex_types::{Memory, MemoryId, Scope, Status, TrustClass};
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
             VALUES ('rvw-' || ?2, ?1, ?2, ?3, 1800000001, 'open')",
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
    // Nothing about them changed, so reconciliation withdraws none.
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

const DAY: u64 = 86_400;

/// A trace recorded at `at`, kept until `until`, that returned `memories`.
async fn trace(store: &StoreHandle, scope: &Scope, at: u64, until: u64, memories: &[MemoryId]) {
    let fused: Vec<_> = memories
        .iter()
        .map(|id| serde_json::json!({ "memory_id": id.to_string() }))
        .collect();
    let trace = serde_json::json!({ "fused": fused }).to_string();
    let insert = Statement::with_params(
        "INSERT INTO recall_trace (trace_id, scope_id, query_hash, recorded_at, expires_at, trace)
         VALUES ('t' || ?2, ?1, 'q', ?2, ?3, ?4)",
        vec![
            Value::from(&ScopeId::of(scope)),
            Value::Integer(i64::try_from(at).unwrap()),
            Value::Integer(i64::try_from(until).unwrap()),
            Value::from(trace),
        ],
    );
    store.txn(vec![insert]).await.unwrap();
}

async fn stale_items(store: &StoreHandle, scope: &Scope) -> Vec<ReviewItem> {
    let filter = ReviewFilter {
        kind: Some(ReviewKind::StaleMemory),
        state: Some(ReviewState::Open),
    };
    let page = ReviewQueue::new()
        .list(store, scope, filter, None, None)
        .await;
    page.unwrap().items
}

/// B-5, D-7, D-21: only what no trace of a covered period returned is flagged,
/// once, and a person keeps it for another period or expires it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b5_a_stale_memory_is_flagged_once_and_a_person_answers() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let now = UnixSeconds::new(NOW);
    let (active, trust) = (Status::Active, TrustClass::Assertion);
    let old = NOW - 200 * DAY;
    let mut ids = Vec::new();
    for (text, created) in [("a", old), ("b", old), ("recalled", old), ("new", NOW)] {
        let id = add_memory(&store, &alice, text, active, trust.clone(), created).await;
        ids.push(id);
    }
    assert_eq!(flag_stale(&store, &alice, now).await.unwrap(), Pass::Off);
    enable(&store, &alice, Worker::Expire).await;

    // No trace, a trace that is too young, and one no longer kept: none of
    // them says that the period is covered.
    assert_eq!(flag_stale(&store, &alice, now).await.unwrap(), Pass::Idle);
    trace(&store, &alice, NOW - DAY, NOW + DAY, &[ids[2]]).await;
    trace(&store, &alice, NOW - 190 * DAY, NOW, &[]).await;
    assert_eq!(flag_stale(&store, &alice, now).await.unwrap(), Pass::Idle);

    // An old reference does not count, a young one does.
    trace(&store, &alice, NOW - 181 * DAY, NOW + 200 * DAY, &[ids[0]]).await;
    let run = ran(flag_stale(&store, &alice, now).await.unwrap());
    assert_eq!((run.retired, run.created), (0, 0));
    let items = stale_items(&store, &alice).await;
    let subjects: Vec<_> = items.iter().map(|item| item.subject.clone()).collect();
    assert_eq!(subjects.len(), 2);
    for id in &ids[..2] {
        assert!(subjects.contains(&id.to_string()));
    }
    assert_eq!(memories(&store, &alice, "active").await, 4);
    assert_eq!(flag_stale(&store, &alice, now).await.unwrap(), Pass::Idle);

    let reviewer = Reviewer::new(&store, &node.ledger);
    let answers = [Resolution::Keep, Resolution::Expire];
    for (item, answer) in items.iter().zip(&answers) {
        let by = person("alice");
        let done = reviewer.resolve(&alice, &item.id, &by, answer, now).await;
        assert_eq!(done.unwrap().resolution.as_deref(), Some(answer.label()));
    }
    assert_eq!(memories(&store, &alice, "active").await, 3);
    assert_eq!(memories(&store, &alice, "expired").await, 1);
    assert_eq!(node.decisions("review.stale").await, 2);
    // Kept: not asked again within the period, and asked after it.
    assert_eq!(flag_stale(&store, &alice, now).await.unwrap(), Pass::Idle);
    let later = UnixSeconds::new(NOW + 180 * DAY);
    trace(&store, &alice, NOW - 1, NOW + 400 * DAY, &[]).await;
    ran(flag_stale(&store, &alice, later).await.unwrap());
    let again = stale_items(&store, &alice).await;
    assert!(again.iter().any(|item| item.subject == items[0].subject));
    node.shutdown().await;
}

/// D-22: an item whose memory was changed or expired since is withdrawn.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d22_a_stale_item_is_withdrawn_when_its_memory_changed() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let now = UnixSeconds::new(NOW);
    enable(&store, &alice, Worker::Expire).await;
    let old = NOW - 200 * DAY;
    let (active, trust) = (Status::Active, TrustClass::Assertion);
    let id = add_memory(&store, &alice, "a", active, trust, old).await;
    trace(&store, &alice, old, NOW + DAY, &[]).await;
    ran(flag_stale(&store, &alice, now).await.unwrap());
    let queue = ReviewQueue::new();
    let kept = queue.collect(&store, &alice, now).await.unwrap();
    assert_eq!(kept.withdrawn, 0);
    let touch = Statement::with_params(
        "UPDATE memory SET updated = ?2 WHERE id = ?1",
        vec![
            Value::from(id.to_string()),
            Value::Integer(i64::try_from(NOW + 1).unwrap()),
        ],
    );
    store.txn(vec![touch]).await.unwrap();
    let gone = queue.collect(&store, &alice, now).await.unwrap();
    assert_eq!(gone.withdrawn, 1);
    assert!(stale_items(&store, &alice).await.is_empty());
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

/// D-22: an answer is about the memory the person was shown. One that changed
/// since the item was opened is neither kept nor expired, even in the second
/// the item was opened and before reconciliation withdraws it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d22_a_memory_that_changed_since_is_not_answered_for() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let now = UnixSeconds::new(NOW);
    enable(&store, &alice, Worker::Expire).await;
    let old = NOW - 200 * DAY;
    trace(&store, &alice, old, NOW + DAY, &[]).await;
    let reviewer = Reviewer::new(&store, &node.ledger);
    let answers = [(Resolution::Keep, NOW), (Resolution::Expire, NOW + 5)];
    for (answer, changed) in answers {
        let (active, trust) = (Status::Active, TrustClass::Assertion);
        let id = add_memory(&store, &alice, answer.label(), active, trust, old).await;
        ran(flag_stale(&store, &alice, now).await.unwrap());
        let items = stale_items(&store, &alice).await;
        let item = items.iter().find(|item| item.subject == id.to_string());
        let item = &item.unwrap().id;
        let change = Statement::with_params(
            "UPDATE memory SET updated = ?2, record = json_set(record, '$.updated', ?2)
             WHERE id = ?1",
            vec![
                Value::from(id.to_string()),
                Value::Integer(i64::try_from(changed).unwrap()),
            ],
        );
        store.txn(vec![change]).await.unwrap();
        let by = person("alice");
        let later = UnixSeconds::new(NOW + 9);
        let refused = reviewer.resolve(&alice, item, &by, &answer, later).await;
        assert!(matches!(refused, Err(Error::Conflict(_))), "{refused:?}");
    }
    assert_eq!(memories(&store, &alice, "active").await, 2);
    assert_eq!(node.decisions("review.stale").await, 0);
    let queue = ReviewQueue::new();
    let gone = queue.collect(&store, &alice, now).await.unwrap();
    assert_eq!(gone.withdrawn, 2);

    // Nor is one that changes while the answer is being written.
    for answer in [Resolution::Keep, Resolution::Expire] {
        let (active, trust) = (Status::Active, TrustClass::Assertion);
        let id = add_memory(&store, &alice, "raced", active, trust, old).await;
        ran(flag_stale(&store, &alice, now).await.unwrap());
        let item = stale_items(&store, &alice).await.remove(0);
        assert_eq!(item.subject, id.to_string());
        let race = format!(
            "CREATE TRIGGER raced AFTER INSERT ON decision_outbox BEGIN
                 UPDATE memory SET updated = {} WHERE id = '{id}'; END",
            NOW + 1
        );
        store.txn(vec![Statement::new(race)]).await.unwrap();
        let by = person("alice");
        let refused = reviewer.resolve(&alice, &item.id, &by, &answer, now).await;
        assert!(matches!(refused, Err(Error::Conflict(_))), "{refused:?}");
        let drop = "DROP TRIGGER raced";
        store.txn(vec![Statement::new(drop)]).await.unwrap();
        let settle = Statement::with_params(
            "UPDATE review_item SET state = 'withdrawn' WHERE item_id = ?1",
            vec![Value::from(item.id)],
        );
        store.txn(vec![settle]).await.unwrap();
        // Out of the next round's way.
        let fresh = Statement::with_params(
            "UPDATE memory SET updated = ?2 WHERE id = ?1",
            vec![
                Value::from(id.to_string()),
                Value::Integer(i64::try_from(NOW).unwrap()),
            ],
        );
        store.txn(vec![fresh]).await.unwrap();
    }
    assert_eq!(memories(&store, &alice, "active").await, 4);
    node.shutdown().await;
}

/// A memory of `text` with the size column the atomizer reads.
async fn long(store: &StoreHandle, scope: &Scope, text: &str, trust: TrustClass) -> MemoryId {
    let id = add_memory(store, scope, text, Status::Active, trust, NOW - 9).await;
    let sized = Statement::with_params(
        "UPDATE memory SET body_bytes = ?2 WHERE id = ?1",
        vec![
            Value::from(id.to_string()),
            Value::Integer(i64::try_from(text.len()).unwrap()),
        ],
    );
    store.txn(vec![sized]).await.unwrap();
    id
}

fn sentence(name: &str, index: usize) -> String {
    format!(
        "The {name} note says in its sentence number {index} that the {name} kite number {index} flies over the bay."
    )
}

fn note(name: &str, sentences: usize) -> String {
    let all: Vec<_> = (0..sentences).map(|index| sentence(name, index)).collect();
    all.join(" ")
}

async fn read(store: &StoreHandle, scope: &Scope, id: MemoryId) -> Memory {
    MemoryRepo::new()
        .get(store, scope, id)
        .await
        .unwrap()
        .unwrap()
}

/// B-2, FR-001: a long memory becomes one memory per claim, each naming it,
/// and it stays behind, superseded. Nothing else changes, and once is enough.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b2_a_long_memory_becomes_its_claims() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let now = UnixSeconds::new(NOW);
    let trust = TrustClass::Evidence;
    let whole = long(&store, &alice, &note("red", 20), trust.clone()).await;
    let short = long(&store, &alice, &note("blue", 3), trust.clone()).await;
    // This text is in the scope already, so it is used and not made again.
    let text = sentence("red", 4);
    let known = long(&store, &alice, &text, TrustClass::Assertion).await;
    let digest = aicortex_store::fingerprint::of_memory(&read(&store, &alice, known).await);
    let until = UnixSeconds::new(NOW + 60);
    let mut txn = TxnBuilder::new();
    txn.push(Statement::with_params(
        "UPDATE memory SET fingerprint = ?2 WHERE id = ?1",
        vec![Value::from(known.to_string()), Value::from(digest)],
    ));
    Lifecycle::set_valid_until(&mut txn, &alice, whole, Some(until));
    store.txn(txn.into_statements()).await.unwrap();

    assert_eq!(atomize(&store, &alice, now).await.unwrap(), Pass::Off);
    enable(&store, &alice, Worker::Atomize).await;
    let run = ran(atomize(&store, &alice, now).await.unwrap());
    assert_eq!((run.state, run.retired), (CurationState::Completed, 1));
    assert_eq!((run.planned_creations, run.created), (19, 19));
    assert_eq!(memories(&store, &alice, "active").await, 21);
    assert_eq!(memories(&store, &alice, "superseded").await, 1);
    assert_eq!(read(&store, &alice, short).await.status, Status::Active);

    let actions = CurationRepo::actions(&store, &alice, &run.id, 0)
        .await
        .unwrap();
    assert_eq!(actions.len(), 20);
    let mut texts = Vec::new();
    for made in &actions[..19] {
        let id = MemoryId::parse(&made.action.subject).unwrap();
        let part = read(&store, &alice, id).await;
        assert_eq!(part.provenance.derived_from, [whole]);
        assert_eq!((&part.trust, part.created.get()), (&trust, NOW - 9));
        texts.push(part.body.text);
    }
    let expected: Vec<_> = (0..20).filter(|index| *index != 4).collect();
    let expected: Vec<_> = expected
        .iter()
        .map(|index| sentence("red", *index))
        .collect();
    assert_eq!(texts, expected);
    // A part is true for as long as the whole was.
    let inherited = "SELECT COUNT(*) AS count FROM memory
        WHERE scope_id = ?1 AND status = 'active' AND valid_until IS NOT NULL";
    assert_eq!(count(&store, &alice, inherited).await, 19);
    // The whole still reads, and says what replaced it.
    let first = MemoryId::parse(&actions[0].action.subject).unwrap();
    let left = read(&store, &alice, whole).await;
    assert_eq!(left.status, Status::Superseded(first));
    assert_eq!(left.body.text, note("red", 20));
    let successor = Lifecycle::new().successor(&store, &alice, whole).await;
    assert_eq!(successor.unwrap(), Some(first));

    assert_eq!(atomize(&store, &alice, now).await.unwrap(), Pass::Idle);
    assert_eq!(node.decisions(aicortex_curate::worker::KIND_RUN).await, 1);
    node.shutdown().await;
}

/// B-9, D-23: what a client may act on is not split, nor a memory one of
/// whose claims the scope holds in a memory that is no longer active.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d23_a_memory_that_would_lose_something_is_left_alone() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let now = UnixSeconds::new(NOW);
    enable(&store, &alice, Worker::Atomize).await;
    let whole = long(&store, &alice, &note("red", 20), TrustClass::Assertion).await;
    let gone = long(&store, &alice, &sentence("red", 7), TrustClass::Assertion).await;
    let digest = aicortex_store::fingerprint::of_memory(&read(&store, &alice, gone).await);
    let retire = Statement::with_params(
        "UPDATE memory SET fingerprint = ?2, status = 'expired',
             record = json_set(record, '$.status', json('{\"state\":\"expired\"}'))
         WHERE id = ?1",
        vec![Value::from(gone.to_string()), Value::from(digest)],
    );
    store.txn(vec![retire]).await.unwrap();
    assert_eq!(atomize(&store, &alice, now).await.unwrap(), Pass::Idle);
    assert_eq!(read(&store, &alice, whole).await.status, Status::Active);

    let promoted = long(&store, &alice, &note("green", 20), TrustClass::Assertion).await;
    let raised = "UPDATE memory SET trust = 'instruction' WHERE id = ?1";
    let raised = Statement::with_params(raised, vec![Value::from(promoted.to_string())]);
    store.txn(vec![raised]).await.unwrap();
    assert_eq!(atomize(&store, &alice, now).await.unwrap(), Pass::Idle);
    node.shutdown().await;
}

/// D-23: a memory is not split while a person has yet to decide something
/// about it, nor when that comes up while the split is being written.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d23_a_memory_with_an_open_question_is_left_alone() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let now = UnixSeconds::new(NOW);
    let scope_id = ScopeId::of(&alice);
    enable(&store, &alice, Worker::Atomize).await;
    let whole = long(&store, &alice, &note("red", 20), TrustClass::Assertion).await;
    let other = MemoryId::now_v7();
    let run = |sql: String| {
        let store = store.clone();
        async move { store.txn(vec![Statement::new(sql)]).await.unwrap() }
    };
    let item = |kind: &str, subject: &str| {
        format!(
            "INSERT INTO review_item (item_id, scope_id, kind, subject, created, state)
             VALUES ('{kind}', '{scope_id}', '{kind}', '{subject}', {NOW}, 'open')"
        )
    };
    for (kind, subject) in [
        ("promotion_request", whole.to_string()),
        ("near_duplicate", format!("{whole}+{other}")),
        ("near_duplicate", format!("{other}+{whole}")),
    ] {
        run(item(kind, &subject)).await;
        assert_eq!(atomize(&store, &alice, now).await.unwrap(), Pass::Idle);
        run("DELETE FROM review_item".to_owned()).await;
    }
    for (index, edge) in ["a", "b"].into_iter().enumerate() {
        run(format!(
            "INSERT INTO edge_source (scope_id, edge_id, memory_id)
             VALUES ('{scope_id}', '{edge}', '{whole}')"
        ))
        .await;
        run(format!(
            "INSERT INTO contradiction
                 (contradiction_id, scope_id, edge_a, edge_b, subject, predicate, detected)
             VALUES ('c{index}', '{scope_id}', 'a', 'b', 's', 'owns', {NOW})"
        ))
        .await;
        assert_eq!(atomize(&store, &alice, now).await.unwrap(), Pass::Idle);
        run("DELETE FROM contradiction".to_owned()).await;
        run("DELETE FROM edge_source".to_owned()).await;
    }

    // The question comes up after the plan was made.
    run(format!(
        "CREATE TRIGGER raced AFTER INSERT ON curation_run BEGIN {}; END",
        item("promotion_request", &whole.to_string())
    ))
    .await;
    let raced = ran(atomize(&store, &alice, now).await.unwrap());
    assert_eq!((raced.retired, raced.created), (0, 0));
    assert_eq!(read(&store, &alice, whole).await.status, Status::Active);

    // Once a person has answered, it is split.
    run("DROP TRIGGER raced".to_owned()).await;
    run("DELETE FROM review_item".to_owned()).await;
    let run = ran(atomize(&store, &alice, now).await.unwrap());
    assert_eq!((run.retired, run.created), (1, 20));
    node.shutdown().await;
}
