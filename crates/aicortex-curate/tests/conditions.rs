//! The conditions the curation workers turn on, each shown from both sides
//! (spec 034 B-1, B-3, B-5, B-6, B-7; D-12, D-16, D-21, D-23, D-24, D-27, D-28).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use std::collections::BTreeSet;

use aicortex_curate::atomize::atomize;
use aicortex_curate::consolidate::consolidate;
use aicortex_curate::digest::digest;
use aicortex_curate::edges::retire_edges;
use aicortex_curate::enrich::enrich;
use aicortex_curate::expire::expire;
use aicortex_curate::stale::flag_stale;
use aicortex_curate::worker::{KIND_RUN, Pass, lease_key};
use aicortex_store::curation_runs::{
    ActionKind, Admission, CurationRun, CurationState, Retirement, RunPlan, SubjectKind,
};
use aicortex_store::curation_tables::{Worker, WorkerConfig};
use aicortex_store::{CurationRepo, MemoryRepo, ScopeId};
use aicortex_types::{Memory, MemoryId, Scope, Status, TrustClass};
use common::{add_contradiction, add_edge, add_memory, count, embed, node, person, scope, trace};
use rahi_store::{Statement, StoreHandle, Value};
use rahi_types::{Error, UnixSeconds};

const NOW: u64 = 1_800_000_000;
const DAY: u64 = 86_400;

async fn enable(store: &StoreHandle, scope: &Scope, worker: Worker, set: &[(&str, i64)]) {
    let config = WorkerConfig {
        enabled: true,
        thresholds: set.iter().map(|(k, v)| ((*k).to_owned(), *v)).collect(),
        ..WorkerConfig::default()
    };
    let by = person("alice");
    CurationRepo::configure(store, scope, worker, &config, &by, UnixSeconds::new(NOW))
        .await
        .unwrap();
}

fn ran(pass: Pass) -> CurationRun {
    match pass {
        Pass::Ran { run, .. } => *run,
        other => panic!("no run: {other:?}"),
    }
}

async fn read(store: &StoreHandle, scope: &Scope, id: MemoryId) -> Memory {
    let found = MemoryRepo::new().get(store, scope, id).await;
    found.unwrap().unwrap()
}

/// Run `sql` with `id` bound as `?1`.
async fn change(store: &StoreHandle, id: MemoryId, sql: &str) {
    let change = Statement::with_params(sql.to_owned(), vec![Value::from(id.to_string())]);
    store.txn(vec![change]).await.unwrap();
}

async fn noted(store: &StoreHandle, scope: &Scope, text: &str, created: u64) -> MemoryId {
    let (active, trust) = (Status::Active, TrustClass::Assertion);
    let id = add_memory(store, scope, text, active, trust, created).await;
    let bytes = text.len();
    change(
        store,
        id,
        &format!("UPDATE memory SET body_bytes = {bytes} WHERE id = ?1"),
    )
    .await;
    id
}

/// What makes a memory one that a worker leaves alone.
const LEFT_ALONE: [(&str, &str); 5] = [
    (
        "correction",
        "UPDATE memory SET kind = 'correction',
             record = json_set(record, '$.kind', 'correction') WHERE id = ?1",
    ),
    (
        "conversation",
        "UPDATE memory SET record = json_set(record, '$.provenance.conversation',
             json('{\"id\":\"c1\",\"turn\":1}')) WHERE id = ?1",
    ),
    (
        "media",
        "UPDATE memory SET record = json_set(record, '$.body.media', json('[{\"digest\":\"sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\",\"media_type\":\"image/png\"}]')) WHERE id = ?1",
    ),
    (
        "due",
        "UPDATE memory SET valid_until = 1799999999 WHERE id = ?1",
    ),
    (
        "digest",
        "UPDATE memory SET record = json_set(record, '$.provenance.extractor',
             json('{\"name\":\"curate.digest\",\"version\":\"1\"}')) WHERE id = ?1",
    ),
];

async fn questions(store: &StoreHandle, scope: &Scope) -> i64 {
    let sql = "SELECT COUNT(*) AS count FROM review_item
        WHERE scope_id = ?1 AND kind = 'near_duplicate' AND state = 'open'";
    count(store, scope, sql).await
}

/// B-3, D-27, D-28: two memories with the same words are merged. When their
/// titles, trust or ends differ a person is asked; when their kinds differ, or
/// one is of those D-27 leaves out, neither happens.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d28_a_merge_needs_every_one_of_its_conditions() {
    let node = node().await;
    let store = node.handle();
    let now = UnixSeconds::new(NOW);
    let cases = [
        (
            "same",
            "UPDATE memory SET updated = updated WHERE id = ?1",
            1,
            0,
        ),
        (
            "title",
            "UPDATE memory SET record = json_set(record, '$.body.title', 'Seat') WHERE id = ?1",
            0,
            1,
        ),
        (
            "trust",
            "UPDATE memory SET trust = 'evidence',
                 record = json_set(record, '$.trust', json('{\"class\":\"evidence\"}')) WHERE id = ?1",
            0,
            1,
        ),
        (
            "end",
            "UPDATE memory SET valid_until = 1900000000 WHERE id = ?1",
            0,
            1,
        ),
        (
            "kind",
            "UPDATE memory SET kind = 'task', record = json_set(record, '$.kind', 'task')
             WHERE id = ?1",
            0,
            0,
        ),
    ];
    let left_alone = LEFT_ALONE.map(|(name, sql)| (name, sql, 0, 0));
    for (name, sql, merged, asked) in cases.into_iter().chain(left_alone) {
        let scope = scope(name);
        enable(&store, &scope, Worker::Consolidate, &[]).await;
        let mut ids = Vec::new();
        for at in [NOW - 1000, NOW - 999] {
            let id = noted(&store, &scope, "The seat is by the window", at).await;
            embed(&store, &scope, id, [1.0, 0.0], NOW - 500).await;
            ids.push(id);
        }
        change(&store, ids[1], sql).await;
        read(&store, &scope, ids[1]).await;
        // Two of the same kind, so that the kind is not what keeps them apart.
        if name == "correction" {
            change(&store, ids[0], sql).await;
        }
        let run = ran(consolidate(&store, &scope, now).await.unwrap());
        assert_eq!(
            (run.state, run.retired),
            (CurationState::Completed, merged),
            "{name}"
        );
        assert_eq!(questions(&store, &scope).await, asked, "{name}");
    }
    node.shutdown().await;
}

/// B-7: a merge refers both of its memories to the Decision of its run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b7_a_merge_refers_to_the_decision_of_its_run() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    enable(&store, &alice, Worker::Consolidate, &[]).await;
    for at in [NOW - 1000, NOW - 999] {
        let id = noted(&store, &alice, "The seat is by the window", at).await;
        embed(&store, &alice, id, [1.0, 0.0], NOW - 500).await;
    }
    let run = consolidate(&store, &alice, UnixSeconds::new(NOW)).await;
    assert_eq!(ran(run.unwrap()).retired, 1);
    let referred = "SELECT COUNT(DISTINCT memory_id) AS count FROM decision_ref
        WHERE scope_id = ?1 AND kind = 'curate'";
    assert_eq!(count(&store, &alice, referred).await, 2);
    let decisions = "SELECT COUNT(DISTINCT decision_id) AS count FROM decision_ref
        WHERE scope_id = ?1 AND kind = 'curate'";
    assert_eq!(count(&store, &alice, decisions).await, 1);
    assert_eq!(node.decisions(KIND_RUN).await, 1);
    node.shutdown().await;
}

fn tale(extra: &str) -> String {
    let all: Vec<_> = (0..20)
        .map(|n| {
            format!(
                "The kite note says in its sentence number {n} that kite {n} flies over the bay."
            )
        })
        .collect();
    format!("{} {extra}", all.join(" "))
}

/// D-23: the atomizer leaves alone what a split would damage, and a memory one
/// of whose parts the gate does not admit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d23_what_a_split_would_damage_is_left_whole() {
    let node = node().await;
    let store = node.handle();
    let now = UnixSeconds::new(NOW);
    let as_it_is = "UPDATE memory SET updated = updated WHERE id = ?1";
    let refused = format!("My token is ghp_{} and it is mine alone.", "x".repeat(36));
    let more = [
        ("split", as_it_is, "", 1),
        ("refused", as_it_is, refused.as_str(), 0),
    ];
    let left_alone = LEFT_ALONE.map(|(name, sql)| (name, sql, "", 0));
    for (name, sql, extra, split) in more.into_iter().chain(left_alone) {
        let scope = scope(name);
        enable(&store, &scope, Worker::Atomize, &[]).await;
        let whole = noted(&store, &scope, &tale(extra), NOW - 9).await;
        change(&store, whole, sql).await;
        read(&store, &scope, whole).await;
        let retired = match atomize(&store, &scope, now).await.unwrap() {
            Pass::Ran { run, .. } => run.retired,
            _ => 0,
        };
        assert_eq!(retired, split, "{name}");
        let status = read(&store, &scope, whole).await.status;
        assert_eq!(status == Status::Active, split == 0, "{name}");
    }
    node.shutdown().await;
}

/// D-24: a part has the title, actor, source, kind and importance of the
/// memory it was part of.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d24_a_part_keeps_what_the_whole_had() {
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    enable(&store, &alice, Worker::Atomize, &[]).await;
    let whole = noted(&store, &alice, &tale(""), NOW - 9).await;
    change(
        &store,
        whole,
        "UPDATE memory SET kind = 'fact', record = json_set(record, '$.kind', 'fact',
             '$.body.title', 'Kites', '$.actor.id', 'somebody', '$.importance.uses', 7)
         WHERE id = ?1",
    )
    .await;
    let whole = read(&store, &alice, whole).await;
    let run = atomize(&store, &alice, UnixSeconds::new(NOW)).await;
    let run = ran(run.unwrap());
    assert!(run.created > 1);
    let actions = CurationRepo::actions(&store, &alice, &run.id, 0).await;
    for made in actions.unwrap() {
        if made.action.action != ActionKind::Create {
            continue;
        }
        let id = MemoryId::parse(&made.action.subject).unwrap();
        let part = read(&store, &alice, id).await;
        assert_eq!(part.body.title, whole.body.title);
        assert_eq!(part.actor, whole.actor);
        assert_eq!(part.provenance.source, whole.provenance.source);
        assert_eq!(part.kind, whole.kind);
        assert_eq!(part.importance, whole.importance);
    }
    node.shutdown().await;
}

/// One pass of each worker, by the worker whose lease and runs it uses.
async fn pass(
    name: &str,
    store: &StoreHandle,
    scope: &Scope,
    now: UnixSeconds,
) -> Result<Pass, Error> {
    match name {
        "expire" => expire(store, scope, now).await,
        "stale" => flag_stale(store, scope, now).await,
        "atomize" => atomize(store, scope, now).await,
        "consolidate" => consolidate(store, scope, now).await,
        "digest" => digest(store, scope, now).await,
        "enrich" => enrich(store, scope, now).await,
        "edges" => retire_edges(store, scope, now).await,
        other => panic!("no worker {other}"),
    }
}

const PASSES: [(&str, Worker); 7] = [
    ("expire", Worker::Expire),
    ("stale", Worker::Expire),
    ("atomize", Worker::Atomize),
    ("consolidate", Worker::Consolidate),
    ("digest", Worker::Digest),
    ("enrich", Worker::Enrich),
    ("edges", Worker::Enrich),
];

/// D-16: each worker's pass ends the runs an earlier pass left open.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d16_every_worker_ends_the_runs_left_open() {
    let node = node().await;
    let store = node.handle();
    let now = UnixSeconds::new(NOW);
    for (name, worker) in PASSES {
        let scope = scope(name);
        enable(&store, &scope, worker, &[]).await;
        let plan = RunPlan {
            worker,
            retirements: BTreeSet::new(),
            creations: 0,
            partial: false,
            unproven_empty: false,
        };
        let left = CurationRepo::begin(&store, &scope, &plan, now).await;
        let Admission::Running(left) = left.unwrap() else {
            panic!("{name}: not admitted");
        };
        pass(name, &store, &scope, now).await.unwrap();
        let left = CurationRepo::run(&store, &scope, &left.id).await.unwrap();
        assert_eq!(left.unwrap().state, CurationState::Failed, "{name}");
    }
    node.shutdown().await;
}

/// B-1: a worker's pass waits for the lease of its scope and worker, and for
/// no other scope's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn b1_every_worker_waits_for_its_lease() {
    let node = node().await;
    let store = node.handle();
    let now = UnixSeconds::new(NOW);
    for (name, worker) in PASSES {
        let (scope, other) = (scope(name), scope(&format!("{name}-other")));
        enable(&store, &scope, worker, &[]).await;
        enable(&store, &other, worker, &[]).await;
        let lease = store.lease(&lease_key(&ScopeId::of(&scope), worker)).await;
        let lease = lease.unwrap();
        let waiting = tokio::spawn({
            let (store, scope) = (store.clone(), scope.clone());
            async move { pass(name, &store, &scope, now).await }
        });
        // Counted in whole passes, not in time: others start later and finish,
        // and this one has not. While the lease is held it never can, however
        // slow the machine is.
        for _ in 0..5 {
            pass(name, &store, &other, now).await.unwrap();
        }
        assert!(!waiting.is_finished(), "{name}: did not wait");
        lease.release().await;
        waiting.await.unwrap().unwrap();
    }
    node.shutdown().await;
}

/// B-6: a digest counts what changed in its period and the contradictions found
/// in it, and names the memories of both.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b6_a_digest_counts_what_changed_and_what_contradicts() {
    const WEEK: u64 = NOW - NOW % (7 * DAY) + 7 * DAY;
    let node = node().await;
    let store = node.handle();
    let alice = scope("alice");
    enable(&store, &alice, Worker::Digest, &[]).await;
    let changed = noted(&store, &alice, "a changed note", NOW).await;
    let one = noted(&store, &alice, "one side", NOW).await;
    let two = noted(&store, &alice, "the other side", NOW).await;
    noted(&store, &alice, "an untouched note", NOW).await;
    let in_period = WEEK + 5;
    change(
        &store,
        changed,
        &format!("UPDATE memory SET updated = {in_period} WHERE id = ?1"),
    )
    .await;
    add_edge(&store, &alice, "a", "Apollo", 1, None, one).await;
    add_edge(&store, &alice, "b", "Hermes", 1, None, two).await;
    let found = add_contradiction(&store, &alice, "a", "b").await;
    let detected = Statement::with_params(
        "UPDATE contradiction SET detected = ?2 WHERE contradiction_id = ?1",
        vec![
            Value::from(found),
            Value::Integer(i64::try_from(in_period).unwrap()),
        ],
    );
    store.txn(vec![detected]).await.unwrap();

    let after = UnixSeconds::new(WEEK + 7 * DAY + 60);
    let run = ran(digest(&store, &alice, after).await.unwrap());
    let actions = CurationRepo::actions(&store, &alice, &run.id, 0).await;
    let id = MemoryId::parse(&actions.unwrap()[0].action.subject).unwrap();
    let written = read(&store, &alice, id).await;
    let body = &written.body.text;
    for line in ["arrived 0", "changed 1", "contradicted 1"] {
        assert!(body.lines().any(|said| said == line), "{line}: {body}");
    }
    let mut named = written.provenance.derived_from.clone();
    named.sort_unstable();
    let mut expected = [changed, one, two];
    expected.sort_unstable();
    assert_eq!(named, expected);
    node.shutdown().await;
}

/// B-5, D-21: a task is stale after 90 days and an observation after 180, no
/// other kind ever is, and a period of 0 means never.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d21_each_kind_has_its_own_period_and_zero_is_never() {
    let node = node().await;
    let store = node.handle();
    let now = UnixSeconds::new(NOW);
    let never = [("task_stale_days", 0), ("observation_stale_days", 0)];
    for (name, set, expected) in [("default", &[][..], 1), ("never", &never[..], 0)] {
        let scope = scope(name);
        enable(&store, &scope, Worker::Expire, set).await;
        let old = NOW - 100 * DAY;
        let task = noted(&store, &scope, "buy a kite", old).await;
        let fact = noted(&store, &scope, "kites fly", old).await;
        noted(&store, &scope, "a kite flew by", old).await;
        for (id, kind) in [(task, "task"), (fact, "fact")] {
            let sql = format!(
                "UPDATE memory SET kind = '{kind}', record = json_set(record, '$.kind', '{kind}')
                 WHERE id = ?1"
            );
            change(&store, id, &sql).await;
        }
        trace(&store, &scope, NOW - 200 * DAY, NOW + DAY, &[]).await;
        flag_stale(&store, &scope, now).await.unwrap();
        let asked = "SELECT COUNT(*) AS count FROM review_item
            WHERE scope_id = ?1 AND kind = 'stale_memory'";
        assert_eq!(count(&store, &scope, asked).await, expected, "{name}");
        let about = format!("{asked} AND subject = '{task}'");
        assert_eq!(count(&store, &scope, about).await, expected, "{name}");
    }
    node.shutdown().await;
}

/// B-11, D-12: every part of a plan that a person could have judged differently
/// makes it another plan.
#[test]
fn d12_a_plan_is_known_by_everything_it_would_do() {
    let retire = |action, subject: &str, successor: Option<&str>| Retirement {
        action,
        subject_kind: SubjectKind::Memory,
        subject: subject.to_owned(),
        successor: successor.map(str::to_owned),
    };
    let plan = |worker, creations, unproven_empty, item: Retirement| RunPlan {
        worker,
        retirements: BTreeSet::from([item]),
        creations,
        partial: false,
        unproven_empty,
    };
    let (supersede, merge) = (ActionKind::Supersede, Worker::Consolidate);
    let first = || retire(supersede, "a", Some("b"));
    let edge = Retirement {
        subject_kind: SubjectKind::Edge,
        ..first()
    };
    let digests: BTreeSet<_> = [
        plan(merge, 0, false, first()),
        plan(Worker::Atomize, 0, false, first()),
        plan(merge, 1, false, first()),
        plan(merge, 0, true, first()),
        plan(merge, 0, false, retire(ActionKind::Expire, "a", Some("b"))),
        plan(merge, 0, false, retire(supersede, "c", Some("b"))),
        plan(merge, 0, false, retire(supersede, "a", Some("c"))),
        plan(merge, 0, false, retire(supersede, "a", None)),
        plan(merge, 0, false, edge),
    ]
    .iter()
    .map(RunPlan::digest)
    .collect();
    assert_eq!(digests.len(), 9);
    let again = plan(merge, 0, false, first()).digest();
    assert!(digests.contains(&again));
}
