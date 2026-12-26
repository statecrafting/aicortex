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
use aicortex_curate::consolidate::consolidate;
use aicortex_curate::digest::{NAMED, digest, quote};
use aicortex_curate::expire::expire;
use aicortex_curate::promotion::Promoter;
use aicortex_curate::stale::flag_stale;
use aicortex_curate::undo::{KIND_UNDO, UNDO_WINDOW_SECS, undo};
use aicortex_curate::worker::Pass;
use aicortex_curate::{
    Resolution, ReviewFilter, ReviewItem, ReviewKind, ReviewQueue, ReviewState, Reviewer,
};
use aicortex_store::curation_runs::{
    ActionKind, Admission, CurationRun, CurationState, MAX_ACTION_ROWS, RunAction, RunPlan,
    SubjectKind,
};
use aicortex_store::curation_tables::{Worker, WorkerConfig};
use aicortex_store::{Authority, CurationRepo, Eraser, Erasure, Lifecycle, MemoryRepo, ScopeId};
use aicortex_types::{Memory, MemoryId, Scope, Status, TrustClass};
use common::{add_memory, count, embed, node, person, scope, trace};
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
    let (active, assertion) = (Status::Active, TrustClass::Assertion);
    let other = add_memory(&store, &alice, "another note", active, assertion, NOW).await;
    let raised = [
        (
            ReviewKind::NearDuplicate,
            format!("{memory}+{other}"),
            vec![memory, other],
        ),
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
        let refused = Reviewer::new(&store, &node.ledger, common::grant::grant())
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

/// FR-006: a pass that is stopped in the middle keeps what it committed, and the
/// next one does the rest and nothing twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr006_a_pass_stopped_in_the_middle_is_finished_by_the_next() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let now = UnixSeconds::new(NOW);
    enable(&store, &alice, Worker::Expire).await;
    let ids = due(&store, &alice, 4, NOW - 1).await;
    // As when another pass takes the lease over: the run ends after two changes.
    let taken = "CREATE TRIGGER taken AFTER INSERT ON curation_action
         WHEN (SELECT COUNT(*) FROM curation_action) = 2 BEGIN
             UPDATE curation_run SET state = 'failed', finished = started
             WHERE run_id = NEW.run_id; END";
    store.txn(vec![Statement::new(taken)]).await.unwrap();
    let stopped = expire(&store, &alice, now).await;
    assert!(matches!(stopped, Err(Error::Conflict(_))), "{stopped:?}");
    assert_eq!(memories(&store, &alice, "expired").await, 2);
    store
        .txn(vec![Statement::new("DROP TRIGGER taken")])
        .await
        .unwrap();

    let run = ran(expire(&store, &alice, now).await.unwrap());
    assert_eq!((run.planned_retirements, run.retired), (2, 2));
    assert_eq!(memories(&store, &alice, "expired").await, 4);
    for id in ids {
        let once = format!(
            "SELECT COUNT(*) AS count FROM curation_action WHERE scope_id = ?1 AND subject = '{id}'"
        );
        assert_eq!(count(&store, &alice, once).await, 1);
    }
    assert_eq!(expire(&store, &alice, now).await.unwrap(), Pass::Idle);
    node.shutdown().await;
}

const DAY: u64 = 86_400;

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

    let reviewer = Reviewer::new(&store, &node.ledger, common::grant::grant());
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
    let reviewer = Reviewer::new(&store, &node.ledger, common::grant::grant());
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

async fn read(store: &StoreHandle, scope: &Scope, id: MemoryId) -> Memory {
    MemoryRepo::new()
        .get(store, scope, id)
        .await
        .unwrap()
        .unwrap()
}

/// Ask a person whether `earlier` and `later` say the same.
async fn ask(store: &StoreHandle, scope: &Scope, earlier: MemoryId, later: MemoryId) {
    let item = Statement::with_params(
        "INSERT INTO review_item (item_id, scope_id, kind, subject, created, state)
         VALUES ('rvw-' || ?2, ?1, 'near_duplicate', ?2, 1800000000, 'open')",
        vec![
            Value::from(&ScopeId::of(scope)),
            Value::from(format!("{earlier}+{later}")),
        ],
    );
    store.txn(vec![item]).await.unwrap();
}

async fn pairs(store: &StoreHandle, scope: &Scope) -> Vec<ReviewItem> {
    let filter = ReviewFilter {
        kind: Some(ReviewKind::NearDuplicate),
        state: Some(ReviewState::Open),
    };
    let page = ReviewQueue::new()
        .list(store, scope, filter, None, None)
        .await;
    page.unwrap().items
}

/// D-26: a person merges a pair or keeps it apart, and a pair that lost one of
/// its memories is withdrawn, or refused when it is answered first.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d26_a_person_answers_a_pair() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let now = UnixSeconds::new(NOW);
    let mut ids = Vec::new();
    for text in ["a", "b", "c", "d"] {
        let (active, trust) = (Status::Active, TrustClass::Assertion);
        ids.push(add_memory(&store, &alice, text, active, trust, NOW - 9).await);
    }
    for (earlier, later) in [(0, 1), (0, 2), (1, 3)] {
        ask(&store, &alice, ids[earlier], ids[later]).await;
    }
    let reviewer = Reviewer::new(&store, &node.ledger, common::grant::grant());
    let resolve = async |pair: String, answer: Resolution| {
        let id = format!("rvw-{pair}");
        let by = person("alice");
        reviewer.resolve(&alice, &id, &by, &answer, now).await
    };
    let merged = resolve(format!("{}+{}", ids[0], ids[1]), Resolution::Merge).await;
    assert_eq!(merged.unwrap().resolution.as_deref(), Some("merge"));
    let kept = resolve(format!("{}+{}", ids[0], ids[2]), Resolution::Distinct).await;
    assert_eq!(kept.unwrap().resolution.as_deref(), Some("distinct"));
    let status = read(&store, &alice, ids[1]).await.status;
    assert_eq!(status, Status::Superseded(ids[0]));
    let successor = Lifecycle::new().successor(&store, &alice, ids[1]).await;
    assert_eq!(successor.unwrap(), Some(ids[0]));
    assert_eq!(memories(&store, &alice, "active").await, 3);
    assert_eq!(memories(&store, &alice, "superseded").await, 1);
    assert_eq!(node.decisions("review.duplicate").await, 2);

    // Neither answer stands for a pair one of which changed since, not even
    // while the answer is being written.
    ask(&store, &alice, ids[2], ids[3]).await;
    let pair = format!("{}+{}", ids[2], ids[3]);
    let race = format!(
        "CREATE TRIGGER raced AFTER INSERT ON decision_outbox BEGIN
             UPDATE memory SET updated = {NOW} WHERE id = '{}'; END",
        ids[2]
    );
    store.txn(vec![Statement::new(race)]).await.unwrap();
    for answer in [Resolution::Merge, Resolution::Distinct] {
        let raced = resolve(pair.clone(), answer).await;
        assert!(matches!(raced, Err(Error::Conflict(_))), "{raced:?}");
    }
    let drop = "DROP TRIGGER raced";
    store.txn(vec![Statement::new(drop)]).await.unwrap();
    let change = Statement::with_params(
        "UPDATE memory SET updated = ?2, record = json_set(record, '$.updated', ?2)
         WHERE id = ?1",
        vec![
            Value::from(ids[2].to_string()),
            Value::Integer(i64::try_from(NOW).unwrap()),
        ],
    );
    store.txn(vec![change]).await.unwrap();
    for answer in [Resolution::Merge, Resolution::Distinct] {
        let changed = resolve(pair.clone(), answer).await;
        assert!(matches!(changed, Err(Error::Conflict(_))), "{changed:?}");
    }

    // Nothing is merged into a memory that is no longer active.
    let late = resolve(format!("{}+{}", ids[1], ids[3]), Resolution::Merge).await;
    assert!(matches!(late, Err(Error::Conflict(_))), "{late:?}");
    assert_eq!(read(&store, &alice, ids[3]).await.status, Status::Active);
    assert_eq!(pairs(&store, &alice).await.len(), 2);
    assert_eq!(node.decisions("review.duplicate").await, 2);
    let queue = ReviewQueue::new();
    let gone = queue.collect(&store, &alice, now).await.unwrap();
    assert_eq!(gone.withdrawn, 2);
    assert!(pairs(&store, &alice).await.is_empty());
    node.shutdown().await;
}

/// D-26: an answer that two texts say the same does not take an instruction
/// out of recall, nor decide a contradiction or a promotion.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d26_a_merge_decides_nothing_else() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let scope_id = ScopeId::of(&alice);
    let now = UnixSeconds::new(NOW);
    let reviewer = Reviewer::new(&store, &node.ledger, common::grant::grant());
    let run = |sql: String| {
        let store = store.clone();
        async move { store.txn(vec![Statement::new(sql)]).await.unwrap() }
    };
    for case in ["instruction", "kind", "contradiction", "request", "race"] {
        let mut ids = Vec::new();
        for text in ["a", "b"] {
            let (active, trust) = (Status::Active, TrustClass::Assertion);
            ids.push(add_memory(&store, &alice, text, active, trust, NOW - 9).await);
        }
        ask(&store, &alice, ids[0], ids[1]).await;
        let id = format!("rvw-{}+{}", ids[0], ids[1]);
        let contradiction = format!(
            "INSERT INTO contradiction
                 (contradiction_id, scope_id, edge_a, edge_b, subject, predicate, detected)
             VALUES ('c-{case}', '{scope_id}', 'e-{case}', 'other', 's', 'owns', {NOW})"
        );
        run(format!(
            "INSERT INTO edge_source (scope_id, edge_id, memory_id)
             VALUES ('{scope_id}', 'e-{case}', '{}')",
            ids[0]
        ))
        .await;
        if case == "instruction" {
            Promoter::new(&store, &node.ledger)
                .promote(
                    common::grant::grant(),
                    &alice,
                    ids[1],
                    &person("alice"),
                    None,
                    UnixSeconds::new(NOW - 5),
                )
                .await
                .unwrap();
        }
        run(match case {
            "instruction" => "SELECT 1".to_owned(),
            "kind" => format!(
                "UPDATE memory SET kind = 'task', record = json_set(record, '$.kind', 'task')
                 WHERE id = '{}'",
                ids[1]
            ),
            "contradiction" => contradiction,
            "request" => format!(
                "INSERT INTO review_item (item_id, scope_id, kind, subject, created, state)
                 VALUES ('p', '{scope_id}', 'promotion_request', '{}', {NOW}, 'open')",
                ids[1]
            ),
            _ => format!(
                "CREATE TRIGGER raced AFTER INSERT ON decision_outbox BEGIN {contradiction}; END"
            ),
        })
        .await;
        let by = person("alice");
        let merged = reviewer
            .resolve(&alice, &id, &by, &Resolution::Merge, now)
            .await;
        assert!(
            matches!(merged, Err(Error::Conflict(_))),
            "{case}: {merged:?}"
        );
        if case == "race" {
            run("DROP TRIGGER raced".to_owned()).await;
        }
        assert_eq!(read(&store, &alice, ids[1]).await.status, Status::Active);
        // Keeping both decides nothing, so it is always possible.
        let kept = reviewer
            .resolve(&alice, &id, &by, &Resolution::Distinct, now)
            .await;
        assert!(kept.is_ok(), "{case}: {kept:?}");
    }
    node.shutdown().await;
}

/// Memories created a second apart, each with its vector.
async fn embedded(store: &StoreHandle, scope: &Scope, all: &[(&str, [f32; 2])]) -> Vec<MemoryId> {
    let mut ids = Vec::new();
    for (index, (text, vector)) in all.iter().enumerate() {
        let (active, trust) = (Status::Active, TrustClass::Assertion);
        let at = NOW - 1000 + u64::try_from(index).unwrap();
        let id = add_memory(store, scope, text, active, trust, at).await;
        embed(store, scope, id, *vector, NOW - 500).await;
        ids.push(id);
    }
    ids
}

/// B-3, FR-002: three memories that say the same leave the earliest one, with
/// every source kept; a similar topic and an unlike vector are not merged.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr002_three_near_duplicates_leave_the_earliest() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let now = UnixSeconds::new(NOW);
    let all = [
        ("The office is in Oslo.", [1.0, 0.0]),
        ("the office is in Oslo", [1.0, 0.0]),
        ("Office is in Oslo!", [0.999, 0.044_7]),
        ("The office is in Oslo.", [0.0, 1.0]),
    ];
    let ids = embedded(&store, &alice, &all).await;
    let other = embedded(&store, &scope("bob"), &all[..1]).await;
    assert_eq!(consolidate(&store, &alice, now).await.unwrap(), Pass::Off);
    enable(&store, &alice, Worker::Consolidate).await;
    let run = ran(consolidate(&store, &alice, now).await.unwrap());
    assert_eq!((run.state, run.retired), (CurationState::Completed, 2));
    for (id, status) in ids.iter().zip([
        Status::Active,
        Status::Superseded(ids[0]),
        Status::Superseded(ids[0]),
        Status::Active,
    ]) {
        let memory = read(&store, &alice, *id).await;
        assert_eq!(memory.status, status);
        assert_eq!(memory.provenance.source.system.as_str(), "test");
    }
    assert_eq!(
        read(&store, &scope("bob"), other[0]).await.status,
        Status::Active
    );
    assert_eq!(memories(&store, &alice, "active").await, 2);
    assert_eq!(memories(&store, &alice, "superseded").await, 2);
    assert!(pairs(&store, &alice).await.is_empty());
    assert_eq!(consolidate(&store, &alice, now).await.unwrap(), Pass::Idle);

    // One that comes later is compared with what was there before.
    let (active, trust) = (Status::Active, TrustClass::Assertion);
    let late = add_memory(&store, &alice, "The office is in Oslo", active, trust, NOW).await;
    embed(&store, &alice, late, [1.0, 0.0], NOW - 100).await;
    let run = ran(consolidate(&store, &alice, now).await.unwrap());
    assert_eq!(run.retired, 1);
    assert_eq!(
        read(&store, &alice, late).await.status,
        Status::Superseded(ids[0])
    );
    node.shutdown().await;
}

/// B-3, FR-003, D-26: a pair that only looks alike is a person's to answer,
/// and is asked about once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr003_a_borderline_pair_is_asked_about_once() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let now = UnixSeconds::new(NOW);
    enable(&store, &alice, Worker::Consolidate).await;
    let ids = embedded(
        &store,
        &alice,
        &[
            ("Flight to Oslo", [1.0, 0.0]),
            ("Flight from Oslo", [1.0, 0.0]),
            ("The rent is 900", [0.0, 1.0]),
            ("The rent is 950", [0.0, 1.0]),
        ],
    )
    .await;
    let run = ran(consolidate(&store, &alice, now).await.unwrap());
    assert_eq!((run.state, run.retired), (CurationState::Completed, 0));
    assert_eq!(memories(&store, &alice, "active").await, 4);
    let items = pairs(&store, &alice).await;
    assert_eq!(items.len(), 2);
    let queue = ReviewQueue::new();
    let reviewer = Reviewer::new(&store, &node.ledger, common::grant::grant());
    for item in &items {
        let shown = queue.evidence(&store, &alice, item).await.unwrap();
        let flight = shown == ids[..2];
        assert!(flight || shown == ids[2..]);
        let answer = if flight {
            Resolution::Distinct
        } else {
            Resolution::Merge
        };
        let by = person("alice");
        let done = reviewer.resolve(&alice, &item.id, &by, &answer, now).await;
        assert_eq!(done.unwrap().resolution.as_deref(), Some(answer.label()));
    }
    assert_eq!(memories(&store, &alice, "active").await, 3);
    assert_eq!(
        read(&store, &alice, ids[3]).await.status,
        Status::Superseded(ids[2])
    );
    assert_eq!(node.decisions("review.duplicate").await, 2);

    // Compared from the start again, the answered pair stays answered.
    let again = "UPDATE curation_position SET at = 0, id = ''";
    store.txn(vec![Statement::new(again)]).await.unwrap();
    ran(consolidate(&store, &alice, now).await.unwrap());
    assert!(pairs(&store, &alice).await.is_empty());
    node.shutdown().await;
}

/// D-44: two memories that say the same stay two when a person kept them apart,
/// also when a third one says it too. The third is merged as ever.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d44_what_a_person_kept_apart_is_not_merged() {
    let node = node().await;
    let store = node.handle();
    let now = UnixSeconds::new(NOW);
    let write = async |sql: String| {
        store.txn(vec![Statement::new(sql)]).await.unwrap();
    };
    let same = [("Oslo is cold", [1.0, 0.0]), ("Oslo is cold.", [1.0, 0.0])];
    let reviewer = Reviewer::new(&store, &node.ledger, common::grant::grant());
    for (name, answer, retired) in [("alice", Some(Resolution::Distinct), 0), ("bob", None, 1)] {
        let scope = scope(name);
        let scope_id = ScopeId::of(&scope);
        enable(&store, &scope, Worker::Consolidate).await;
        let ids = embedded(&store, &scope, &same).await;
        if let Some(answer) = answer {
            ask(&store, &scope, ids[0], ids[1]).await;
            let asked = pairs(&store, &scope).await;
            let by = person(name);
            let done = reviewer.resolve(&scope, &asked[0].id, &by, &answer, now);
            done.await.unwrap();
        }
        let run = ran(consolidate(&store, &scope, now).await.unwrap());
        assert_eq!(
            (run.state, run.retired),
            (CurationState::Completed, retired)
        );
        assert!(
            pairs(&store, &scope).await.is_empty(),
            "nobody is asked again"
        );

        // A third one, made between the two and compared after the second, so
        // that the second finds it before the first does.
        write(format!(
            "DELETE FROM curation_position WHERE scope_id = '{scope_id}'"
        ))
        .await;
        let between = NOW - 1000;
        write(format!(
            "UPDATE memory SET created = {}, record = json_set(record, '$.created', {0})
             WHERE id = '{}'",
            between + 5,
            ids[1]
        ))
        .await;
        let (active, trust) = (Status::Active, TrustClass::Assertion);
        let third = add_memory(&store, &scope, "oslo is cold", active, trust, between + 2).await;
        embed(&store, &scope, third, [1.0, 0.0], NOW - 400).await;
        write(format!(
            "UPDATE embedding SET updated = {} WHERE memory_id = '{}'",
            NOW - 600,
            ids[1]
        ))
        .await;
        let run = ran(consolidate(&store, &scope, now).await.unwrap());
        assert_eq!((run.state, run.retired), (CurationState::Completed, 1));
        let first = Status::Superseded(ids[0]);
        assert_eq!(read(&store, &scope, third).await.status, first);
        let second = if retired == 0 { Status::Active } else { first };
        assert_eq!(read(&store, &scope, ids[1]).await.status, second);
    }

    // The answer closes no other question: both are still compared with a third
    // that is only alike.
    let dave = scope("dave");
    enable(&store, &dave, Worker::Consolidate).await;
    let all = [same[0], same[1], ("Oslo is cold today", [1.0, 0.0])];
    let ids = embedded(&store, &dave, &all).await;
    ask(&store, &dave, ids[0], ids[1]).await;
    let asked = pairs(&store, &dave).await;
    let by = person("dave");
    let done = reviewer.resolve(&dave, &asked[0].id, &by, &Resolution::Distinct, now);
    done.await.unwrap();
    let run = ran(consolidate(&store, &dave, now).await.unwrap());
    assert_eq!(run.retired, 0);
    let open = pairs(&store, &dave).await;
    let mut open: Vec<_> = open.into_iter().map(|item| item.subject).collect();
    open.sort_unstable();
    let mut expected = [0, 1].map(|index| format!("{}+{}", ids[index], ids[2]));
    expected.sort_unstable();
    assert_eq!(open, expected);
    node.shutdown().await;
}

/// D-28: while a person has yet to decide something about one of two memories
/// that say the same, a person decides about the two as well.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d28_a_memory_with_an_open_question_is_not_merged() {
    let node = node().await;
    let store = node.handle();
    let now = UnixSeconds::new(NOW);
    let run = |sql: String| {
        let store = store.clone();
        async move { store.txn(vec![Statement::new(sql)]).await.unwrap() }
    };
    let question = |scope_id: &ScopeId, id: MemoryId| {
        format!(
            "INSERT INTO review_item (item_id, scope_id, kind, subject, created, state)
             VALUES ('q-{id}', '{scope_id}', 'promotion_request', '{id}', {NOW}, 'open')"
        )
    };
    let same = [("Oslo is cold", [1.0, 0.0]), ("Oslo is cold.", [1.0, 0.0])];
    for (name, asked) in [("alice", 0), ("bob", 1)] {
        let scope = scope(name);
        enable(&store, &scope, Worker::Consolidate).await;
        let ids = embedded(&store, &scope, &same).await;
        run(question(&ScopeId::of(&scope), ids[asked])).await;
        let done = ran(consolidate(&store, &scope, now).await.unwrap());
        assert_eq!((done.state, done.retired), (CurationState::Completed, 0));
        let items = pairs(&store, &scope).await;
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].subject, format!("{}+{}", ids[0], ids[1]));
    }

    let carol = scope("carol");
    enable(&store, &carol, Worker::Consolidate).await;
    let ids = embedded(&store, &carol, &same).await;
    let scope_id = ScopeId::of(&carol);
    for sql in [
        format!(
            "INSERT INTO edge_source (scope_id, edge_id, memory_id)
             VALUES ('{scope_id}', 'a', '{}')",
            ids[0]
        ),
        format!(
            "INSERT INTO contradiction
                 (contradiction_id, scope_id, edge_a, edge_b, subject, predicate, detected)
             VALUES ('c', '{scope_id}', 'a', 'b', 's', 'owns', {NOW})"
        ),
    ] {
        run(sql).await;
    }
    let done = ran(consolidate(&store, &carol, now).await.unwrap());
    assert_eq!(done.retired, 0);
    assert_eq!(pairs(&store, &carol).await.len(), 1);

    // The question comes up after the plan was made.
    for (name, asked) in [("dave", 0), ("erin", 1)] {
        let scope = scope(name);
        enable(&store, &scope, Worker::Consolidate).await;
        let ids = embedded(&store, &scope, &same).await;
        run(format!(
            "CREATE TRIGGER raced AFTER INSERT ON curation_run BEGIN {}; END",
            question(&ScopeId::of(&scope), ids[asked])
        ))
        .await;
        let done = ran(consolidate(&store, &scope, now).await.unwrap());
        run("DROP TRIGGER raced".to_owned()).await;
        assert_eq!((done.state, done.retired), (CurationState::Completed, 0));
        assert_eq!(memories(&store, &scope, "active").await, 2);
    }
    node.shutdown().await;
}

/// B-7, FR-004: an undo brings back what a run retired, records itself, and
/// the workers do not do the same again by themselves.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b7_fr004_an_undo_restores_what_a_run_retired() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let owner = person("alice");
    let at = UnixSeconds::new;
    let ids = due(&store, &alice, 3, NOW - 1).await;
    enable(&store, &alice, Worker::Expire).await;
    let run = ran(expire(&store, &alice, at(NOW)).await.unwrap());
    // One was erased after the run, so it stays gone.
    let gone = Statement::with_params(
        "UPDATE memory SET status = 'erased',
             record = json_set(record, '$.status', json('{\"state\":\"erased\"}'))
         WHERE id = ?1",
        vec![Value::from(ids[2].to_string())],
    );
    store.txn(vec![gone]).await.unwrap();

    let other = undo(&store, &alice, &run.id, &person("bob"), at(NOW + 5)).await;
    assert!(matches!(other, Err(Error::Unauthorized(_))), "{other:?}");
    let late = at(NOW + UNDO_WINDOW_SECS + 1);
    let late = undo(&store, &alice, &run.id, &owner, late).await;
    assert!(matches!(late, Err(Error::Conflict(_))), "{late:?}");
    let elsewhere = undo(&store, &scope("bob"), &run.id, &person("bob"), at(NOW)).await;
    assert!(
        matches!(elsewhere, Err(Error::NotFound(_))),
        "{elsewhere:?}"
    );
    assert_eq!(memories(&store, &alice, "active").await, 0);

    let done = undo(&store, &alice, &run.id, &owner, at(NOW + 5))
        .await
        .unwrap();
    assert_eq!((done.restored, &done.left), (2, &vec![ids[2].to_string()]));
    for id in &ids[..2] {
        assert_eq!(read(&store, &alice, *id).await.status, Status::Active);
    }
    let counted = "SELECT count FROM scope_counter
        WHERE scope_id = ?1 AND status = 'active' AND kind = 'observation'";
    assert_eq!(count(&store, &alice, counted).await, 2);
    // Repeating it finds nothing left to do.
    let again = undo(&store, &alice, &run.id, &owner, at(NOW + 6))
        .await
        .unwrap();
    assert_eq!((again.restored, again.left.len()), (0, 1));
    assert_eq!(node.decisions(KIND_UNDO).await, 1);

    // It does not expire again at the end it already had, only at a later one.
    let pass = expire(&store, &alice, at(NOW + 10)).await.unwrap();
    assert_eq!(pass, Pass::Idle);
    let mut txn = TxnBuilder::new();
    Lifecycle::set_valid_until(&mut txn, &alice, ids[0], Some(at(NOW + 20)));
    store.txn(txn.into_statements()).await.unwrap();
    let run = ran(expire(&store, &alice, at(NOW + 30)).await.unwrap());
    assert_eq!(run.retired, 1);
    node.shutdown().await;
}

/// B-7, FR-004: an undo reads all that a run recorded, also what does not fit
/// one page of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b7_an_undo_reaches_past_the_first_page() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let at = UnixSeconds::new;
    let ids = due(&store, &alice, 2, NOW - 1).await;
    enable(&store, &alice, Worker::Expire).await;
    let run = ran(expire(&store, &alice, at(NOW)).await.unwrap());
    // As many more as a page holds, each of a memory that is gone.
    let more = "INSERT INTO curation_action
            (run_id, scope_id, worker, action, subject_kind, subject, prior_status,
             new_status, retires, at)
        WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?2)
        SELECT run_id, scope_id, worker, action, subject_kind, 'gone ' || i, prior_status,
               new_status, retires, at
        FROM n, (SELECT * FROM curation_action WHERE run_id = ?1 LIMIT 1)";
    let page = Value::from(MAX_ACTION_ROWS);
    let more = Statement::with_params(more, vec![Value::from(run.id.as_str()), page]);
    // The run's last own change then comes after them.
    let last = "UPDATE curation_action SET seq = (SELECT MAX(seq) + 1 FROM curation_action)
        WHERE run_id = ?1 AND subject = ?2";
    let last = Statement::with_params(
        last,
        vec![
            Value::from(run.id.as_str()),
            Value::from(ids[1].to_string()),
        ],
    );
    store.txn(vec![more, last]).await.unwrap();

    let done = undo(&store, &alice, &run.id, &person("alice"), at(NOW + 5))
        .await
        .unwrap();
    assert_eq!(done.restored, 2);
    assert_eq!(done.left.len(), usize::try_from(MAX_ACTION_ROWS).unwrap());
    for id in ids {
        assert_eq!(read(&store, &alice, id).await.status, Status::Active);
    }
    node.shutdown().await;
}

/// B-7, D-29: a merge is undone, and the pair is a person's from then on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d29_an_undone_merge_is_not_made_again() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let now = UnixSeconds::new(NOW);
    let same = [("Oslo is cold", [1.0, 0.0]), ("Oslo is cold.", [1.0, 0.0])];
    let ids = embedded(&store, &alice, &same).await;
    enable(&store, &alice, Worker::Consolidate).await;
    let run = ran(consolidate(&store, &alice, now).await.unwrap());
    assert_eq!(run.retired, 1);
    let done = undo(&store, &alice, &run.id, &person("alice"), now).await;
    assert_eq!(done.unwrap().restored, 1);
    assert_eq!(read(&store, &alice, ids[1]).await.status, Status::Active);
    let successor = Lifecycle::new().successor(&store, &alice, ids[1]).await;
    assert_eq!(successor.unwrap(), None);

    let start = "UPDATE curation_position SET at = 0, id = ''";
    store.txn(vec![Statement::new(start)]).await.unwrap();
    let run = ran(consolidate(&store, &alice, now).await.unwrap());
    assert_eq!(run.retired, 0);
    assert_eq!(pairs(&store, &alice).await.len(), 1);
    // That run changed nothing, so there is nothing to undo.
    let empty = undo(&store, &alice, &run.id, &person("alice"), now).await;
    assert!(matches!(empty, Err(Error::Conflict(_))), "{empty:?}");
    node.shutdown().await;
}

/// D-31: no other worker acts on a digest, though two of them say the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d31_the_other_workers_leave_digests_alone() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let same = [("arrived 3", [1.0, 0.0]), ("arrived 3.", [1.0, 0.0])];
    let ids = embedded(&store, &alice, &same).await;
    let digests = "UPDATE memory SET kind = 'reference', record = json_set(record,
            '$.kind', 'reference', '$.provenance.extractor',
            json('{\"name\":\"curate.digest\",\"version\":\"1\"}'))";
    store.txn(vec![Statement::new(digests)]).await.unwrap();
    for worker in [Worker::Consolidate, Worker::Expire] {
        enable(&store, &alice, worker).await;
    }
    // Long after, with traces that never recalled anything.
    let later = NOW + 400 * DAY;
    trace(&store, &alice, NOW, later + DAY, &[]).await;
    let later = UnixSeconds::new(later);
    assert_eq!(
        ran(consolidate(&store, &alice, later).await.unwrap()).retired,
        0
    );
    expire(&store, &alice, later).await.unwrap();
    flag_stale(&store, &alice, later).await.unwrap();
    assert!(pairs(&store, &alice).await.is_empty());
    assert!(stale_items(&store, &alice).await.is_empty());
    for id in ids {
        assert_eq!(read(&store, &alice, id).await.status, Status::Active);
    }
    node.shutdown().await;
}

/// B-7, D-29: undoing a run expires what it made, except what somebody changed
/// since.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d29_an_undo_withdraws_what_a_run_made() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let now = UnixSeconds::new(NOW);
    enable(&store, &alice, Worker::Digest).await;
    let plan = RunPlan {
        worker: Worker::Digest,
        retirements: std::collections::BTreeSet::new(),
        creations: 2,
        partial: false,
        unproven_empty: false,
    };
    let Admission::Running(run) = CurationRepo::begin(&store, &alice, &plan, now)
        .await
        .unwrap()
    else {
        panic!("the plan is admitted");
    };
    let mut made = Vec::new();
    for text in ["one", "two"] {
        let (active, trust) = (Status::Active, TrustClass::Assertion);
        let id = add_memory(&store, &alice, text, active, trust, NOW).await;
        let action = RunAction {
            action: ActionKind::Create,
            subject_kind: SubjectKind::Memory,
            subject: id.to_string(),
            prior: None,
            new: Status::Active.into(),
        };
        let mut txn = TxnBuilder::new();
        CurationRepo::stage_action(&mut txn, &alice, &run.id, &action, now).unwrap();
        store.txn(txn.into_statements()).await.unwrap();
        made.push(id);
    }
    CurationRepo::finish(&store, &alice, &run.id, CurationState::Completed, now)
        .await
        .unwrap();
    let touched = Statement::with_params(
        "UPDATE memory SET updated = updated + 5,
             record = json_set(record, '$.updated', updated + 5) WHERE id = ?1",
        vec![Value::from(made[1].to_string())],
    );
    store.txn(vec![touched]).await.unwrap();

    let owner = person("alice");
    let later = UnixSeconds::new(NOW + 60);
    let done = undo(&store, &alice, &run.id, &owner, later).await.unwrap();
    assert_eq!((done.restored, done.withdrawn), (0, 1));
    assert_eq!(done.left, vec![made[1].to_string()]);
    assert_eq!(read(&store, &alice, made[0]).await.status, Status::Expired);
    assert_eq!(read(&store, &alice, made[1]).await.status, Status::Active);
    // The counters moved with it, which this checks too.
    assert_eq!(memories(&store, &alice, "expired").await, 1);
    let again = undo(&store, &alice, &run.id, &owner, later).await.unwrap();
    assert_eq!((again.withdrawn, again.left.len()), (0, 1));
    node.shutdown().await;
}

/// The start of the first whole period after [`NOW`], and a time when it is over.
const WEEK: u64 = NOW - NOW % (7 * DAY) + 7 * DAY;
const AFTER: UnixSeconds = UnixSeconds::new(WEEK + 7 * DAY + 60);

async fn note(store: &StoreHandle, scope: &Scope, text: &str, trust: TrustClass) -> MemoryId {
    add_memory(store, scope, text, Status::Active, trust, WEEK + 10).await
}

/// The one digest of `scope`, as stored.
async fn digested(store: &StoreHandle, scope: &Scope) -> Memory {
    #[derive(serde::Deserialize)]
    struct Row {
        id: String,
    }
    let rows: Vec<Row> = store
        .query_consistent(
            "SELECT memory_id AS id FROM provenance
             WHERE scope_id = ?1 AND extractor_name = 'curate.digest'",
            vec![Value::from(&ScopeId::of(scope))],
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    read(store, scope, MemoryId::parse(&rows[0].id).unwrap()).await
}

/// B-6, D-31: a digest names what a period held, once, and holds no text of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b6_a_digest_names_what_arrived_and_holds_no_text() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let old = add_memory(
        &store,
        &alice,
        "an older note",
        Status::Active,
        TrustClass::Assertion,
        NOW,
    )
    .await;
    let kite = note(&store, &alice, "a red kite", TrustClass::Assertion).await;
    let heron = note(&store, &alice, "a blue heron", TrustClass::Assertion).await;
    let hidden = add_memory(
        &store,
        &alice,
        "a doubtful gull",
        Status::Quarantined,
        TrustClass::Assertion,
        WEEK + 10,
    )
    .await;
    ask(&store, &alice, kite, heron).await;
    assert_eq!(digest(&store, &alice, AFTER).await.unwrap(), Pass::Off);
    enable(&store, &alice, Worker::Digest).await;
    let run = ran(digest(&store, &alice, AFTER).await.unwrap());
    assert_eq!((run.created, run.retired), (1, 0));
    let written = digested(&store, &alice).await;
    assert_eq!(written.kind.label(), "reference");
    assert_eq!(written.trust, TrustClass::Assertion);
    for text in ["kite", "heron", "gull", "older"] {
        assert!(!written.body.text.contains(text), "{}", written.body.text);
    }
    let mut named = written.provenance.derived_from.clone();
    named.sort();
    let mut expected = vec![kite, heron];
    expected.sort();
    assert_eq!(named, expected);
    assert!(!written.body.text.contains(&hidden.to_string()));
    assert!(!written.body.text.contains(&old.to_string()));

    let body = &written.body.text;
    let period = format!("digest from {WEEK} to {}", WEEK + 7 * DAY);
    assert!(body.starts_with(&period), "{body}");
    // One that arrived is in quarantine, and counted.
    for line in ["arrived 3", "changed 0", "waiting 1", "contradicted 0"] {
        assert!(body.lines().any(|said| said == line), "{line}: {body}");
    }
    // Two under arrived, and the same two under waiting.
    assert_eq!(body.matches("\n- ").count(), 4);

    // Told once.
    assert_eq!(digest(&store, &alice, AFTER).await.unwrap(), Pass::Idle);

    // The undo expires it, and the period is not told again.
    let done = undo(&store, &alice, &run.id, &person("alice"), AFTER)
        .await
        .unwrap();
    assert_eq!((done.restored, done.withdrawn, done.left.len()), (0, 1, 0));
    assert_eq!(
        read(&store, &alice, written.id).await.status,
        Status::Expired
    );
    let again = undo(&store, &alice, &run.id, &person("alice"), AFTER)
        .await
        .unwrap();
    assert_eq!((again.withdrawn, again.left.len()), (0, 0));
    assert_eq!(digest(&store, &alice, AFTER).await.unwrap(), Pass::Idle);
    node.shutdown().await;
}

/// D-31: a digest speaks of its own scope, never of another one of the same
/// owner, and is as weak as the weakest memory it names.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d31_a_digest_stays_in_its_scope() {
    let node = node().await;
    let store = node.handle();
    let own = scope("alice");
    let project = Scope::project(
        own.owner.clone(),
        aicortex_types::ProjectKey::new("apollo").unwrap(),
    );
    let mine = note(&store, &own, "a private note", TrustClass::Evidence).await;
    let other = note(&store, &own, "a second one", TrustClass::Assertion).await;
    let theirs = note(&store, &project, "a project note", TrustClass::Assertion).await;
    ask(&store, &project, theirs, mine).await;
    for scope in [&own, &project] {
        enable(&store, scope, Worker::Digest).await;
        ran(digest(&store, scope, AFTER).await.unwrap());
    }
    let personal = digested(&store, &own).await;
    assert_eq!(personal.trust, TrustClass::Evidence);
    let apollo = digested(&store, &project).await;
    assert_eq!(apollo.trust, TrustClass::Assertion);
    // Even where a review item of the project names a personal memory.
    assert_eq!(apollo.provenance.derived_from, vec![theirs]);
    for id in [mine, other] {
        assert!(personal.body.text.contains(&id.to_string()));
        assert!(!apollo.body.text.contains(&id.to_string()));
    }
    assert!(!personal.body.text.contains(&theirs.to_string()));
    node.shutdown().await;
}

/// D-31: a period names a bounded number, an empty one gets no digest, and one
/// that somebody changed is not undone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d31_a_digest_is_bounded_and_an_empty_period_has_none() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    enable(&store, &alice, Worker::Digest).await;
    assert_eq!(digest(&store, &alice, AFTER).await.unwrap(), Pass::Idle);
    for index in 0..=NAMED {
        note(
            &store,
            &alice,
            &format!("note {index}"),
            TrustClass::Assertion,
        )
        .await;
    }
    let run = ran(digest(&store, &alice, AFTER).await.unwrap());
    let written = digested(&store, &alice).await;
    let arrived = format!("\narrived {}\n", NAMED + 1);
    assert!(written.body.text.contains(&arrived));
    let named = written.body.text.matches("\n- ").count();
    assert_eq!(named, usize::try_from(NAMED).unwrap());

    // A later one does not tell of the digest itself.
    let next = UnixSeconds::new(AFTER.get() + 7 * DAY);
    assert_eq!(digest(&store, &alice, next).await.unwrap(), Pass::Idle);

    let touched = Statement::with_params(
        "UPDATE memory SET updated = updated + 5,
             record = json_set(record, '$.updated', updated + 5) WHERE id = ?1",
        vec![Value::from(written.id.to_string())],
    );
    store.txn(vec![touched]).await.unwrap();
    let done = undo(&store, &alice, &run.id, &person("alice"), next).await;
    let done = done.unwrap();
    assert_eq!(
        (done.withdrawn, done.left),
        (0, vec![written.id.to_string()])
    );
    node.shutdown().await;
}

/// B-10, D-31: a digest that only counts names nothing and still costs a unit,
/// so a spent budget stops it too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d31_a_digest_that_names_nothing_costs_one_unit() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let (held, trust) = (Status::Quarantined, TrustClass::Assertion);
    add_memory(&store, &alice, "held back", held, trust, WEEK + DAY).await;
    enable(&store, &alice, Worker::Digest).await;
    let week = u32::try_from(7 * DAY).unwrap();
    CurationRepo::set_budget(&store, &alice, 0, week)
        .await
        .unwrap();
    let run = ran(digest(&store, &alice, AFTER).await.unwrap());
    assert_eq!((run.state, run.created), (CurationState::Exhausted, 0));

    CurationRepo::set_budget(&store, &alice, 1, week)
        .await
        .unwrap();
    let run = ran(digest(&store, &alice, AFTER).await.unwrap());
    assert_eq!((run.state, run.created), (CurationState::Completed, 1));
    let written = digested(&store, &alice).await;
    assert!(written.body.text.contains("\narrived 1\n"));
    assert!(!written.body.text.contains("\n- "));
    let used = "SELECT used AS count FROM curation_budget WHERE scope_id = ?1";
    assert_eq!(count(&store, &alice, used).await, 1);
    node.shutdown().await;
}

/// FR-005, B-9: a digest quotes each memory it names in an envelope of its own,
/// as it is when read. One made of assertions is an assertion, and so is one
/// that names an instruction.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr005_a_digest_is_quoted_when_read_and_an_instruction_makes_it_an_assertion() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let owner = person("alice");
    let promoted = common::promoted("alice", "dec-1");
    let rule = note(&store, &alice, "always feed the kite", promoted).await;
    let heron = note(&store, &alice, "a blue heron", TrustClass::Assertion).await;
    enable(&store, &alice, Worker::Digest).await;
    let run = ran(digest(&store, &alice, AFTER).await.unwrap());
    let written = digested(&store, &alice).await;
    assert_eq!(written.trust, TrustClass::Assertion);

    let shown = async |id: MemoryId| {
        let (said, quoted) = quote(&store, &alice, id).await.unwrap().unwrap();
        assert_eq!((said.from, said.to), (WEEK, WEEK + 7 * DAY));
        assert_eq!((said.arrived.count, said.arrived.memories.len()), (2, 2));
        serde_json::to_string(&quoted).unwrap()
    };
    let both = shown(written.id).await;
    assert_eq!(both.matches("<<<AICORTEX_MEMORY ").count(), 2);
    assert!(both.contains("feed the kite") && both.contains("blue heron"));

    // An erased memory has no quote, and one in quarantine neither.
    for (id, state, left) in [(rule, "erased", 1), (heron, "quarantined", 0)] {
        let gone = Statement::with_params(
            "UPDATE memory SET status = ?2, record = json_set(record, '$.status',
                 json_object('state', ?2)) WHERE id = ?1",
            vec![Value::from(id.to_string()), Value::from(state)],
        );
        store.txn(vec![gone]).await.unwrap();
        let quoted = shown(written.id).await;
        assert_eq!(
            quoted.matches("<<<AICORTEX_MEMORY ").count(),
            left,
            "{state}"
        );
    }

    // Taken back, it can still be read; any other memory is no digest, and
    // neither is one of another scope.
    let done = undo(&store, &alice, &run.id, &owner, AFTER).await.unwrap();
    assert_eq!(done.withdrawn, 1);
    shown(written.id).await;
    assert!(quote(&store, &alice, heron).await.unwrap().is_none());
    let bob = scope("bob");
    assert!(quote(&store, &bob, written.id).await.unwrap().is_none());
    node.shutdown().await;
}

/// B-6, D-31: a digest names the oldest memories first, and when there are too
/// many it is the newest that it leaves out. Ids do not say which is older: an
/// import brings in old memories late.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d31_a_digest_names_the_oldest_first() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let mut newest_first = Vec::new();
    for index in 0..=u64::from(NAMED) {
        let (active, trust) = (Status::Active, TrustClass::Assertion);
        let created = WEEK + DAY - index;
        let id = add_memory(&store, &alice, "a note", active, trust, created).await;
        newest_first.push(id.to_string());
    }
    assert!(
        newest_first.is_sorted(),
        "each id is later than the one before"
    );
    enable(&store, &alice, Worker::Digest).await;
    ran(digest(&store, &alice, AFTER).await.unwrap());

    let written = digested(&store, &alice).await;
    let lines = written.body.text.lines();
    let named: Vec<_> = lines.filter_map(|line| line.strip_prefix("- ")).collect();
    let oldest: Vec<_> = newest_first[1..].iter().rev().collect();
    assert_eq!(named, oldest);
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

fn tale(name: &str, sentences: usize) -> String {
    let all: Vec<_> = (0..sentences).map(|index| sentence(name, index)).collect();
    all.join(" ")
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
    let whole = long(&store, &alice, &tale("red", 20), trust.clone()).await;
    let short = long(&store, &alice, &tale("blue", 3), trust.clone()).await;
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
    assert_eq!(left.body.text, tale("red", 20));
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
    let whole = long(&store, &alice, &tale("red", 20), TrustClass::Assertion).await;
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

    let promoted = long(&store, &alice, &tale("green", 20), TrustClass::Assertion).await;
    let raised = "UPDATE memory SET trust = 'instruction' WHERE id = ?1";
    let raised = Statement::with_params(raised, vec![Value::from(promoted.to_string())]);
    store.txn(vec![raised]).await.unwrap();
    assert_eq!(atomize(&store, &alice, now).await.unwrap(), Pass::Idle);
    node.shutdown().await;
}

/// D-23, D-25: more memories than one pass reads, none of which can be split,
/// do not keep a later one from its turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d25_memories_left_alone_do_not_hold_up_the_rest() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let now = UnixSeconds::new(NOW);
    enable(&store, &alice, Worker::Atomize).await;
    let gone = long(&store, &alice, &sentence("red", 0), TrustClass::Assertion).await;
    let digest = aicortex_store::fingerprint::of_memory(&read(&store, &alice, gone).await);
    let retire = Statement::with_params(
        "UPDATE memory SET fingerprint = ?2, status = 'expired',
             record = json_set(record, '$.status', json('{\"state\":\"expired\"}'))
         WHERE id = ?1",
        vec![Value::from(gone.to_string()), Value::from(digest)],
    );
    store.txn(vec![retire]).await.unwrap();
    for _ in 0..201 {
        long(&store, &alice, &tale("red", 16), TrustClass::Assertion).await;
    }
    let last = long(&store, &alice, &tale("green", 20), TrustClass::Assertion).await;

    let Pass::Ran { run, more } = atomize(&store, &alice, now).await.unwrap() else {
        panic!("the first pass keeps how far it read");
    };
    assert_eq!((run.retired, run.created, more), (0, 0, true));
    let Pass::Ran { run, more } = atomize(&store, &alice, now).await.unwrap() else {
        panic!("the second pass goes on from there");
    };
    // It came round to the start, so nothing calls for another pass at once.
    assert_eq!((run.retired, run.created, more), (1, 20, false));
    assert_ne!(read(&store, &alice, last).await.status, Status::Active);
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
    let whole = long(&store, &alice, &tale("red", 20), TrustClass::Assertion).await;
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

/// B-7, D-29: an undo brings the whole back and expires its parts, and the
/// memory is then not split again by itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b7_an_undone_split_leaves_the_whole_and_stays_undone() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let now = UnixSeconds::new(NOW);
    enable(&store, &alice, Worker::Atomize).await;
    let whole = long(&store, &alice, &tale("red", 20), TrustClass::Assertion).await;
    let run = ran(atomize(&store, &alice, now).await.unwrap());
    let undone = undo(&store, &alice, &run.id, &person("alice"), now)
        .await
        .unwrap();
    assert_eq!((undone.restored, undone.withdrawn), (1, 20));
    assert!(undone.left.is_empty());
    assert_eq!(read(&store, &alice, whole).await.status, Status::Active);
    assert_eq!(memories(&store, &alice, "active").await, 1);
    // Not even once the parts are gone.
    store
        .txn(vec![Statement::new(
            "UPDATE memory SET fingerprint = id WHERE status = 'expired'",
        )])
        .await
        .unwrap();
    assert_eq!(atomize(&store, &alice, now).await.unwrap(), Pass::Idle);
    node.shutdown().await;
}

/// D-24: a text the scope holds already stays as it is, and nothing is split
/// when that memory is retired while the split is being written.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d24_a_memory_that_says_a_part_already_is_left_as_it_is() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let now = UnixSeconds::new(NOW);
    enable(&store, &alice, Worker::Atomize).await;
    let whole = long(&store, &alice, &tale("red", 20), TrustClass::Assertion).await;
    let known = long(&store, &alice, &sentence("red", 0), TrustClass::Assertion).await;
    let digest = aicortex_store::fingerprint::of_memory(&read(&store, &alice, known).await);
    let hold = Statement::with_params(
        "UPDATE memory SET fingerprint = ?2 WHERE id = ?1",
        vec![Value::from(known.to_string()), Value::from(digest)],
    );
    let race = format!(
        "CREATE TRIGGER raced AFTER INSERT ON curation_run BEGIN
             UPDATE memory SET status = 'expired' WHERE id = '{known}'; END"
    );
    store.txn(vec![hold, Statement::new(race)]).await.unwrap();
    let raced = ran(atomize(&store, &alice, now).await.unwrap());
    assert_eq!((raced.retired, raced.created), (0, 0));
    assert_eq!(read(&store, &alice, whole).await.status, Status::Active);

    for sql in [
        "DROP TRIGGER raced".to_owned(),
        format!("UPDATE memory SET status = 'active' WHERE id = '{known}'"),
    ] {
        store.txn(vec![Statement::new(sql)]).await.unwrap();
    }
    let before = read(&store, &alice, known).await;
    let run = ran(atomize(&store, &alice, now).await.unwrap());
    assert_eq!((run.retired, run.created), (1, 19));
    assert_eq!(read(&store, &alice, known).await, before);
    let sources =
        "SELECT COUNT(*) AS count FROM memory_source s JOIN memory m ON m.id = s.memory_id
        WHERE m.scope_id = ?1 AND s.scope_id = ?1 AND m.id NOT IN (
            SELECT memory_id FROM memory_derivation WHERE scope_id = ?1)";
    let gained = count(&store, &alice, sources).await;
    assert_eq!(gained, 0, "the memory gains no source");
    assert_eq!(
        read(&store, &alice, whole).await.status,
        Status::Superseded(known)
    );
    // Erasing that memory leaves the whole superseded and the parts as they are.
    let authority = Authority::of(person("alice")).because("subject_request");
    let erasure = Erasure::new(&alice, known, &authority, now);
    let erased = Eraser::new()
        .erase(&store, &node.ledger, &erasure)
        .await
        .unwrap();
    assert!(erased.cascaded.is_empty());
    assert_eq!(
        read(&store, &alice, whole).await.status,
        Status::Superseded(known)
    );
    assert_eq!(memories(&store, &alice, "active").await, 19);
    node.shutdown().await;
}

/// B-10: a scope whose budget is spent changes nothing and says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b10_a_split_without_budget_changes_nothing() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let now = UnixSeconds::new(NOW);
    enable(&store, &alice, Worker::Atomize).await;
    let whole = long(&store, &alice, &tale("red", 20), TrustClass::Assertion).await;
    CurationRepo::set_budget(&store, &alice, 0, 60)
        .await
        .unwrap();
    let run = ran(atomize(&store, &alice, now).await.unwrap());
    assert_eq!(run.state, CurationState::Exhausted);
    assert_eq!((run.retired, run.created), (0, 0));
    assert_eq!(read(&store, &alice, whole).await.status, Status::Active);
    node.shutdown().await;
}

/// D-24, 014 D-28: no part is stored of a memory that is erased while its split
/// is being written, and erasing a split memory takes every part.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d24_no_part_outlives_an_erased_original() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let now = UnixSeconds::new(NOW);
    enable(&store, &alice, Worker::Atomize).await;
    let whole = long(&store, &alice, &tale("red", 20), TrustClass::Assertion).await;
    let race = format!(
        "CREATE TRIGGER raced AFTER INSERT ON curation_run BEGIN
             UPDATE memory SET status = 'erased' WHERE id = '{whole}'; END"
    );
    store.txn(vec![Statement::new(race)]).await.unwrap();
    let raced = ran(atomize(&store, &alice, now).await.unwrap());
    assert_eq!((raced.retired, raced.created), (0, 0));
    let parts = "SELECT COUNT(*) AS count FROM memory_derivation WHERE scope_id = ?1";
    assert_eq!(count(&store, &alice, parts).await, 0);

    for sql in [
        "DROP TRIGGER raced".to_owned(),
        format!("UPDATE memory SET status = 'active' WHERE id = '{whole}'"),
    ] {
        store.txn(vec![Statement::new(sql)]).await.unwrap();
    }
    ran(atomize(&store, &alice, now).await.unwrap());
    assert_eq!(count(&store, &alice, parts).await, 20);
    let authority = Authority::of(person("alice")).because("subject_request");
    let erasure = Erasure::new(&alice, whole, &authority, now);
    let erased = Eraser::new()
        .erase(&store, &node.ledger, &erasure)
        .await
        .unwrap();
    assert_eq!(erased.cascaded.len(), 20);
    assert_eq!(memories(&store, &alice, "active").await, 0);
    assert_eq!(count(&store, &alice, parts).await, 0);
    node.shutdown().await;
}

/// D-23, 014 D-28: a part is not planned for splitting, however long it is, so
/// the atomizer never makes a part of a part.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d23_a_long_part_is_not_split_again() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    let now = UnixSeconds::new(NOW);
    enable(&store, &alice, Worker::Atomize).await;
    // No sentence ends in it, and each part of it is over the limit below.
    let words: Vec<_> = (0..600).map(|index| format!("word{index}")).collect();
    long(&store, &alice, &words.join(" "), TrustClass::Assertion).await;
    let run = ran(atomize(&store, &alice, now).await.unwrap());
    assert!(run.created > 1, "{run:?}");
    let config = WorkerConfig {
        enabled: true,
        thresholds: [("atomize_over_bytes".to_owned(), 10)].into(),
        ..WorkerConfig::default()
    };
    CurationRepo::configure(
        &store,
        &alice,
        Worker::Atomize,
        &config,
        &person("alice"),
        now,
    )
    .await
    .unwrap();
    let longest = "SELECT MAX(body_bytes) AS count FROM memory
        WHERE scope_id = ?1 AND status = 'active'";
    assert!(count(&store, &alice, longest).await > 10);
    assert_eq!(atomize(&store, &alice, now).await.unwrap(), Pass::Idle);
    node.shutdown().await;
}
