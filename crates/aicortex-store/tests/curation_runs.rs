//! Curation runs (spec 034 B-7, B-10 to B-13, FR-008): the valve, the hold,
//! the release, the budget and the record.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use aicortex_store::curation_runs::{
    ActionKind, Admission, CurationRun, CurationState, HoldReason, KIND_RELEASE, Mark, Retirement,
    RunAction, RunPlan, SubjectKind,
};
use aicortex_store::curation_tables::{DEFAULT_WINDOW_SECS, Position, Valve, Worker, WorkerConfig};
use aicortex_store::{Authority, CurationRepo, Eraser, ScopeId};
use aicortex_types::{MemoryId, Scope, Status};
use rahi_store::{Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, UnixSeconds};

const START: u64 = 1_800_000_000;
const NOW: UnixSeconds = UnixSeconds::new(START);

async fn enable(store: &StoreHandle, scope: &Scope, worker: Worker, valve: Valve) {
    let config = WorkerConfig {
        enabled: true,
        valve,
        ..WorkerConfig::default()
    };
    CurationRepo::configure(store, scope, worker, &config, &common::sub("alice"), NOW)
        .await
        .unwrap();
}

/// The default valve with the share rule out of the way.
fn count_only() -> Valve {
    Valve {
        share_floor: 1_000,
        ..Valve::default()
    }
}

/// A plan that supersedes `count` memories named after `tag`.
fn plan(worker: Worker, tag: &str, count: usize) -> RunPlan {
    RunPlan {
        worker,
        retirements: (0..count)
            .map(|index| Retirement {
                action: ActionKind::Supersede,
                subject_kind: SubjectKind::Memory,
                subject: format!("{tag}-{index}"),
                successor: None,
            })
            .collect(),
        creations: 0,
        partial: false,
        unproven_empty: false,
    }
}

/// `plan`, creating `creations` outputs as well.
fn creating(creations: u32, plan: RunPlan) -> RunPlan {
    RunPlan { creations, ..plan }
}

fn retired(subject: &str) -> RunAction {
    RunAction {
        action: ActionKind::Supersede,
        subject_kind: SubjectKind::Memory,
        subject: subject.to_owned(),
        prior: Some(Status::Active.into()),
        new: Status::Superseded(MemoryId::now_v7()).into(),
    }
}

fn created(subject_kind: SubjectKind, subject: &str) -> RunAction {
    RunAction {
        action: ActionKind::Create,
        subject_kind,
        subject: subject.to_owned(),
        prior: None,
        new: Status::Active.into(),
    }
}

async fn record(
    store: &StoreHandle,
    scope: &Scope,
    run: &str,
    actions: &[RunAction],
    now: UnixSeconds,
) -> Result<(), Error> {
    let mut txn = TxnBuilder::new();
    for action in actions {
        CurationRepo::stage_action(&mut txn, scope, run, action, now)?;
    }
    store.txn(txn.into_statements()).await.map(|_| ())
}

async fn begin(store: &StoreHandle, scope: &Scope, plan: &RunPlan, now: u64) -> Admission {
    CurationRepo::begin(store, scope, plan, UnixSeconds::new(now))
        .await
        .unwrap()
}

fn running(admission: Admission) -> CurationRun {
    match admission {
        Admission::Running(run) => run,
        other => panic!("not admitted: {other:?}"),
    }
}

fn held(admission: Admission) -> (CurationRun, String) {
    match admission {
        Admission::Held { run, plan } => (run, plan),
        other => panic!("not held: {other:?}"),
    }
}

/// Run `plan` to its end: every retirement recorded, then completed.
async fn complete(store: &StoreHandle, scope: &Scope, plan: &RunPlan, now: u64) {
    let run = running(begin(store, scope, plan, now).await);
    let at = UnixSeconds::new(now);
    let actions: Vec<_> = plan
        .retirements
        .iter()
        .map(|item| retired(&item.subject))
        .collect();
    record(store, scope, &run.id, &actions, at).await.unwrap();
    CurationRepo::finish(store, scope, &run.id, CurationState::Completed, at)
        .await
        .unwrap();
}

async fn count(node: &common::Node, scope: &Scope, table: &str, filter: &str) -> u64 {
    common::count(
        node,
        &format!("SELECT COUNT(*) AS count FROM {table} WHERE scope_id = ?1 AND {filter}"),
        vec![Value::from(&ScopeId::of(scope))],
    )
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b8_a_worker_that_is_off_opens_no_run() {
    let node = common::node().await;
    let store = node.handle();
    let alice = common::scope("alice");
    let one = plan(Worker::Atomize, "m", 1);
    assert_eq!(begin(&store, &alice, &one, START).await, Admission::Off);
    enable(&store, &alice, Worker::Digest, Valve::default()).await;
    assert_eq!(begin(&store, &alice, &one, START).await, Admission::Off);
    assert_eq!(count(&node, &alice, "curation_run", "1 = 1").await, 0);
    assert_eq!(count(&node, &alice, "review_item", "1 = 1").await, 0);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr008_a_plan_one_over_the_limit_is_held_and_writes_nothing() {
    let node = common::node().await;
    let store = node.handle();
    let alice = common::scope("alice");
    enable(&store, &alice, Worker::Consolidate, count_only()).await;
    let over = plan(Worker::Consolidate, "m", 101);
    let (run, waiting) = held(begin(&store, &alice, &over, START).await);
    assert_eq!(run.hold_reason, Some(HoldReason::RetirementLimit));
    assert_eq!((run.planned_retirements, run.valve_limit), (101, 100));
    assert_eq!(waiting, run.id);

    // The act and its record share a transaction, so a held run's act aborts.
    let refused = store
        .txn({
            let mut txn = TxnBuilder::new();
            txn.push(Statement::with_params(
                "INSERT INTO curation_budget VALUES (?1, 1, 1, 1, 1)",
                vec![Value::from(&ScopeId::of(&alice))],
            ));
            CurationRepo::stage_action(&mut txn, &alice, &run.id, &retired("m-0"), NOW).unwrap();
            txn.into_statements()
        })
        .await;
    assert!(matches!(refused, Err(Error::Conflict(_))), "{refused:?}");
    assert_eq!(count(&node, &alice, "curation_budget", "1 = 1").await, 0);
    assert_eq!(count(&node, &alice, "curation_action", "1 = 1").await, 0);

    // The same plan asked again waits on the same item; it raises no second.
    let (again, same) = held(begin(&store, &alice, &over, START + 60).await);
    assert_ne!(again.id, run.id);
    assert_eq!(same, run.id);
    assert_eq!(
        count(&node, &alice, "review_item", "kind = 'held_run'").await,
        1
    );

    let exact = plan(Worker::Consolidate, "m", 100);
    running(begin(&store, &alice, &exact, START + 61).await);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b11_the_share_applies_above_the_floor_to_the_workers_own_live_outputs() {
    let node = common::node().await;
    let store = node.handle();
    let alice = common::scope("alice");
    enable(&store, &alice, Worker::Enrich, Valve::default()).await;
    // No outputs of its own: the floor is all it has (D-11).
    let (none, _) = held(begin(&store, &alice, &plan(Worker::Enrich, "a", 26), START).await);
    assert_eq!(none.hold_reason, Some(HoldReason::RetirementShare));
    assert_eq!((none.live_outputs, none.valve_limit), (0, 25));
    let floor = running(begin(&store, &alice, &plan(Worker::Enrich, "a", 25), START).await);
    CurationRepo::finish(&store, &alice, &floor.id, CurationState::Failed, NOW)
        .await
        .unwrap();

    let grow = creating(201, plan(Worker::Enrich, "none", 0));
    let grow = running(begin(&store, &alice, &grow, START).await);
    let names: Vec<String> = (0..201).map(|index| format!("edge-{index}")).collect();
    let mut txn = TxnBuilder::new();
    for (index, name) in names.iter().enumerate() {
        // The last one is no longer live, so it does not count.
        let status = if index == 200 { "superseded" } else { "active" };
        txn.push(Statement::with_params(
            "INSERT INTO edge (edge_id, scope_id, subject, predicate, object_literal, confidence,
                 extractor, extractor_version, valid_from, status, created)
             VALUES (?1, ?2, ?1, 'works_at', 'x', 1000, 'test', 1, 1, ?3, 1)",
            vec![
                Value::from(name.as_str()),
                Value::from(&ScopeId::of(&alice)),
                Value::from(status),
            ],
        ));
        let action = created(SubjectKind::Edge, name);
        CurationRepo::stage_action(&mut txn, &alice, &grow.id, &action, NOW).unwrap();
    }
    store.txn(txn.into_statements()).await.unwrap();
    let (share, _) = held(begin(&store, &alice, &plan(Worker::Enrich, "b", 41), START).await);
    assert_eq!(share.hold_reason, Some(HoldReason::RetirementShare));
    assert_eq!((share.live_outputs, share.valve_limit), (200, 40));
    running(begin(&store, &alice, &plan(Worker::Enrich, "b", 40), START).await);
    // Another worker's outputs are not this one's.
    enable(&store, &alice, Worker::Atomize, Valve::default()).await;
    let (other, _) = held(begin(&store, &alice, &plan(Worker::Atomize, "b", 26), START).await);
    assert_eq!(other.live_outputs, 0);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr008_two_runs_in_one_window_share_the_valve() {
    let node = common::node().await;
    let store = node.handle();
    let alice = common::scope("alice");
    enable(&store, &alice, Worker::Expire, count_only()).await;
    complete(&store, &alice, &plan(Worker::Expire, "a", 60), START).await;
    let second = plan(Worker::Expire, "b", 41);
    let (run, _) = held(begin(&store, &alice, &second, START + 10).await);
    assert_eq!(run.window_used, 60);
    assert_eq!(count(&node, &alice, "review_item", "1 = 1").await, 1);
    // What an open run planned and never did is given back when it ends.
    let open = running(begin(&store, &alice, &plan(Worker::Expire, "c", 40), START + 11).await);
    held(begin(&store, &alice, &plan(Worker::Expire, "d", 1), START + 12).await);
    let open_runs = CurationRepo::open_runs(&store, &alice, Worker::Expire)
        .await
        .unwrap();
    assert_eq!(open_runs, vec![open.clone()]);
    CurationRepo::finish(&store, &alice, &open.id, CurationState::Failed, NOW)
        .await
        .unwrap();
    complete(&store, &alice, &plan(Worker::Expire, "d", 2), START + 13).await;
    // The window slides: a day after the first run, only the last two count.
    let later = START + u64::from(DEFAULT_WINDOW_SECS);
    let run = running(begin(&store, &alice, &plan(Worker::Expire, "e", 98), later).await);
    assert_eq!(run.window_used, 2);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn b11_concurrent_runs_cannot_both_pass() {
    let node = common::node().await;
    let store = node.handle();
    let alice = common::scope("alice");
    enable(&store, &alice, Worker::Expire, count_only()).await;
    let plans: Vec<RunPlan> = (0..6)
        .map(|index| plan(Worker::Expire, &format!("p{index}"), 60))
        .collect();
    let mut tasks = Vec::new();
    for plan in plans {
        let (store, alice) = (store.clone(), alice.clone());
        tasks.push(tokio::spawn(async move {
            matches!(
                begin(&store, &alice, &plan, START).await,
                Admission::Running(_)
            )
        }));
    }
    let mut passed = 0;
    for task in tasks {
        passed += u32::from(task.await.unwrap());
    }
    assert_eq!(passed, 1);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr008_a_release_admits_one_plan_once_and_leaves_the_valve() {
    let node = common::node().await;
    let store = node.handle();
    let alice = common::scope("alice");
    let owner = common::sub("alice");
    enable(&store, &alice, Worker::Expire, count_only()).await;
    let over = plan(Worker::Expire, "m", 101);
    let (_, waiting) = held(begin(&store, &alice, &over, START).await);

    let release = |scope, by| CurationRepo::release(&store, scope, &waiting, by, NOW);
    let stranger = common::sub("operator");
    let refused = release(&alice, &stranger).await;
    assert!(
        matches!(refused, Err(Error::Unauthorized(_))),
        "{refused:?}"
    );
    let bob = common::scope("bob");
    let elsewhere = release(&bob, &bob.owner).await;
    assert!(
        matches!(elsewhere, Err(Error::NotFound(_))),
        "{elsewhere:?}"
    );
    assert_eq!(count(&node, &alice, "decision_outbox", "1 = 1").await, 0);

    let (one, two) = tokio::join!(release(&alice, &owner), release(&alice, &owner));
    assert!(one.is_ok() != two.is_ok(), "{one:?} {two:?}");
    let decision = one.or(two).unwrap();
    assert!(decision.as_str().starts_with(KIND_RELEASE));
    for (table, filter) in [
        (
            "decision_outbox",
            format!("decision_id = '{}'", decision.as_str()),
        ),
        (
            "review_item",
            format!(
                "state = 'resolved' AND resolution = 'release' AND decision_id = '{}'",
                decision.as_str()
            ),
        ),
        (
            "curation_held_plan",
            "state = 'released' AND released_by = 'sub-alice'".to_owned(),
        ),
    ] {
        assert_eq!(count(&node, &alice, table, &filter).await, 1, "{table}");
    }

    // Another plan of the same size is not the one released.
    held(
        begin(
            &store,
            &alice,
            &plan(Worker::Expire, "other", 101),
            START + 1,
        )
        .await,
    );
    let run = running(begin(&store, &alice, &over, START + 2).await);
    assert_eq!(run.released_plan.as_deref(), Some(waiting.as_str()));
    assert_eq!(run.valve_limit, 100);
    CurationRepo::finish(&store, &alice, &run.id, CurationState::Failed, NOW)
        .await
        .unwrap();
    // Consumed, though the run retired nothing: once is once.
    let (_, fresh) = held(begin(&store, &alice, &over, START + 3).await);
    assert_ne!(fresh, waiting);
    let config = CurationRepo::config(&store, &alice, Worker::Expire).await;
    assert_eq!(config.unwrap().valve, count_only());

    // What a released plan retires still fills the window.
    CurationRepo::release(&store, &alice, &fresh, &owner, NOW)
        .await
        .unwrap();
    complete(&store, &alice, &over, START + 4).await;
    let (after, _) = held(begin(&store, &alice, &plan(Worker::Expire, "z", 1), START + 5).await);
    assert_eq!(after.window_used, 101);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b12_b13_an_unproven_empty_result_is_held_and_a_partial_one_retires_nothing() {
    let node = common::node().await;
    let store = node.handle();
    let alice = common::scope("alice");
    enable(&store, &alice, Worker::Enrich, Valve::default()).await;
    let empty = RunPlan {
        unproven_empty: true,
        ..plan(Worker::Enrich, "m", 1)
    };
    let (run, _) = held(begin(&store, &alice, &empty, START).await);
    assert_eq!(run.hold_reason, Some(HoldReason::EmptyResult));

    let partial = RunPlan {
        partial: true,
        ..plan(Worker::Enrich, "m", 1)
    };
    let refused = CurationRepo::begin(&store, &alice, &partial, NOW).await;
    assert!(matches!(refused, Err(Error::Validation(_))), "{refused:?}");

    let cut = creating(1, plan(Worker::Enrich, "m", 2));
    let run = running(begin(&store, &alice, &cut, START).await);
    CurationRepo::mark_partial(&store, &alice, &run.id)
        .await
        .unwrap();
    let retire = record(&store, &alice, &run.id, &[retired("m-0")], NOW).await;
    assert!(matches!(retire, Err(Error::Conflict(_))), "{retire:?}");
    let create = [created(SubjectKind::Memory, "new-1")];
    record(&store, &alice, &run.id, &create, NOW).await.unwrap();
    // It creates what it planned, and no more.
    let more = [created(SubjectKind::Memory, "new-2")];
    let more = record(&store, &alice, &run.id, &more, NOW).await;
    assert!(matches!(more, Err(Error::Conflict(_))), "{more:?}");
    CurationRepo::finish(&store, &alice, &run.id, CurationState::Exhausted, NOW)
        .await
        .unwrap();
    let run = CurationRepo::run(&store, &alice, &run.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((run.retired, run.created), (0, 1));
    assert_eq!(run.state, CurationState::Exhausted);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b7_a_run_records_every_change_with_its_prior_and_new_status() {
    let node = common::node().await;
    let store = node.handle();
    let (alice, bob) = (common::scope("alice"), common::scope("bob"));
    enable(&store, &alice, Worker::Atomize, Valve::default()).await;
    let split = creating(1, plan(Worker::Atomize, "m", 1));
    let run = running(begin(&store, &alice, &split, START).await);
    let done = [created(SubjectKind::Memory, "atom-1"), retired("m-0")];
    record(&store, &alice, &run.id, &done, NOW).await.unwrap();
    let read = CurationRepo::actions(&store, &alice, &run.id, 0)
        .await
        .unwrap();
    let actions: Vec<_> = read
        .iter()
        .map(|recorded| recorded.action.clone())
        .collect();
    assert_eq!(actions, done);
    let rest = CurationRepo::actions(&store, &alice, &run.id, read[0].seq).await;
    assert_eq!(rest.unwrap(), read[1..]);
    assert!(
        CurationRepo::actions(&store, &bob, &run.id, 0)
            .await
            .unwrap()
            .is_empty()
    );

    // One more than planned, a repeat, and another scope's run all abort.
    for (scope, action) in [
        (&alice, retired("m-1")),
        (&alice, done[0].clone()),
        (&bob, created(SubjectKind::Memory, "atom-2")),
    ] {
        let refused = record(&store, scope, &run.id, &[action], NOW).await;
        assert!(matches!(refused, Err(Error::Conflict(_))), "{refused:?}");
    }
    // Prose is not an id or a status, so it cannot be recorded as one.
    let mut prose = retired("Dana works at Acme");
    let refused = record(&store, &alice, &run.id, &[prose.clone()], NOW).await;
    assert!(matches!(refused, Err(Error::Validation(_))), "{refused:?}");
    prose.subject = "m-2".to_owned();
    prose.new = Mark {
        status: "Dana works at Acme".to_owned(),
        by: None,
    };
    let refused = record(&store, &alice, &run.id, &[prose], NOW).await;
    assert!(matches!(refused, Err(Error::Validation(_))), "{refused:?}");
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b10_a_scope_spends_its_budget_once_per_period_across_workers() {
    let node = common::node().await;
    let store = node.handle();
    let (alice, bob) = (common::scope("alice"), common::scope("bob"));
    for scope in [&alice, &bob] {
        enable(&store, scope, Worker::Atomize, Valve::default()).await;
        enable(&store, scope, Worker::Enrich, Valve::default()).await;
    }
    let one = running(begin(&store, &alice, &plan(Worker::Atomize, "m", 0), START).await).id;
    let two = running(begin(&store, &alice, &plan(Worker::Enrich, "m", 0), START).await).id;
    let bobs = running(begin(&store, &bob, &plan(Worker::Enrich, "m", 0), START).await).id;
    let spend = |scope, run, units, at| {
        let store = store.clone();
        async move {
            CurationRepo::spend(&store, scope, run, units, UnixSeconds::new(at))
                .await
                .unwrap()
        }
    };
    CurationRepo::set_budget(&store, &alice, 10, 100)
        .await
        .unwrap();
    assert!(spend(&alice, &one, 6, START).await);
    assert!(!spend(&alice, &two, 5, START + 1).await, "over the budget");
    assert!(spend(&alice, &two, 4, START + 1).await);
    assert!(!spend(&alice, &one, 1, START + 99).await);
    assert!(spend(&alice, &one, 1, START + 100).await, "a new period");
    // An unconfigured scope has the default, and its own count.
    assert!(!spend(&bob, &bobs, 10_001, START).await);
    assert!(spend(&bob, &bobs, 10_000, START).await);
    assert!(!spend(&bob, &one, 1, START).await, "not this scope's run");
    CurationRepo::finish(&store, &alice, &one, CurationState::Completed, NOW)
        .await
        .unwrap();
    assert!(!spend(&alice, &one, 1, START + 101).await, "a closed run");
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_worker_caught_by_a_scope_erasure_writes_nothing_more() {
    let node = common::node().await;
    let store = node.handle();
    let alice = common::scope("alice");
    enable(&store, &alice, Worker::Expire, Valve::default()).await;
    let run = running(begin(&store, &alice, &plan(Worker::Expire, "m", 1), START).await);
    let (_, waiting) = held(begin(&store, &alice, &plan(Worker::Expire, "n", 99), START).await);
    Eraser::new()
        .erase_scope(
            &store,
            &node.ledger,
            &alice,
            &Authority::of(alice.owner.clone()).because("subject_request"),
            100,
            NOW,
        )
        .await
        .unwrap();
    let act = record(&store, &alice, &run.id, &[retired("m-0")], NOW).await;
    assert!(matches!(act, Err(Error::Conflict(_))), "{act:?}");
    assert!(
        !CurationRepo::spend(&store, &alice, &run.id, 1, NOW)
            .await
            .unwrap()
    );
    let next = begin(&store, &alice, &plan(Worker::Expire, "m", 1), START).await;
    assert_eq!(next, Admission::Off);
    let release = CurationRepo::release(&store, &alice, &waiting, &alice.owner, NOW).await;
    assert!(matches!(release, Err(Error::NotFound(_))), "{release:?}");
    for table in ["curation_run", "curation_action", "curation_budget"] {
        assert_eq!(count(&node, &alice, table, "1 = 1").await, 0, "{table}");
    }
    node.shutdown().await;
}

/// 034 D-25: a worker's position is kept per scope and worker, and only its
/// open run moves it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d25_only_an_open_run_moves_its_workers_position() {
    let node = common::node().await;
    let store = node.handle();
    let (alice, bob) = (common::scope("alice"), common::scope("bob"));
    let worker = Worker::Consolidate;
    enable(&store, &alice, worker, count_only()).await;
    let run = running(begin(&store, &alice, &plan(worker, "m", 0), START).await);
    let move_to = async |scope: &Scope, at: i64, id: &str| {
        let mut txn = TxnBuilder::new();
        let position = Position {
            at,
            id: id.to_owned(),
        };
        CurationRepo::stage_position(&mut txn, scope, &run.id, &position)?;
        store.txn(txn.into_statements()).await.map(|_| position)
    };
    let start = CurationRepo::position(&store, &alice, worker).await;
    assert_eq!(start.unwrap(), Position::default());
    move_to(&alice, 5, "m-1").await.unwrap();
    let last = move_to(&alice, 9, "m-2").await.unwrap();
    let foreign = move_to(&bob, 9, "m-2").await;
    assert!(matches!(foreign, Err(Error::Conflict(_))), "{foreign:?}");
    let prose = move_to(&alice, 9, "what it said").await;
    assert!(matches!(prose, Err(Error::Validation(_))), "{prose:?}");

    CurationRepo::finish(&store, &alice, &run.id, CurationState::Completed, NOW)
        .await
        .unwrap();
    let ended = move_to(&alice, 12, "m-3").await;
    assert!(matches!(ended, Err(Error::Conflict(_))), "{ended:?}");
    let kept = CurationRepo::position(&store, &alice, worker).await;
    assert_eq!(kept.unwrap(), last);
    let other = CurationRepo::position(&store, &alice, Worker::Enrich).await;
    assert_eq!(other.unwrap(), Position::default());
    node.shutdown().await;
}
