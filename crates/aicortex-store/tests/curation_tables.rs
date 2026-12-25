//! The curation tables (spec 034 B-8, B-10, B-11, D-10): off by default, the
//! upgrade from version 20, and scope erasure.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use std::collections::BTreeMap;

use aicortex_store::curation_tables::{Valve, Worker, WorkerConfig};
use aicortex_store::{Authority, CURATION_VERSION, CurationRepo, Eraser, RefKind, ScopeId};
use rahi_store::{Statement, StoreHandle, Value};
use rahi_types::{Error, UnixSeconds};
use serde::Deserialize;

const NOW: UnixSeconds = UnixSeconds::new(1_800_000_000);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b8_every_worker_is_off_with_the_specified_defaults_until_configured() {
    let node = common::node().await;
    let store = node.handle();
    let (alice, bob) = (common::scope("alice"), common::scope("bob"));
    for worker in Worker::ALL {
        let config = CurationRepo::config(&store, &alice, *worker).await.unwrap();
        assert!(!config.enabled, "{} is on", worker.label());
        assert_eq!(config.valve.retirement_limit, 100);
        assert_eq!(config.valve.window_secs, 24 * 60 * 60);
        assert_eq!(config.valve.share_percent, 20);
        assert_eq!(config.valve.share_floor, 25);
    }

    let wanted = WorkerConfig {
        enabled: true,
        valve: Valve {
            retirement_limit: 7,
            ..Valve::default()
        },
        thresholds: BTreeMap::from([("similarity_permille".to_owned(), 950)]),
    };
    let who = common::sub("alice");
    CurationRepo::configure(&store, &alice, Worker::Atomize, &wanted, &who, NOW)
        .await
        .unwrap();
    let read = |scope, worker| CurationRepo::config(&store, scope, worker);
    assert_eq!(read(&alice, Worker::Atomize).await.unwrap(), wanted);
    assert!(!read(&alice, Worker::Digest).await.unwrap().enabled);
    assert!(!read(&bob, Worker::Atomize).await.unwrap().enabled);

    for bad in [
        WorkerConfig {
            valve: Valve {
                share_percent: 101,
                ..Valve::default()
            },
            ..WorkerConfig::default()
        },
        WorkerConfig {
            valve: Valve {
                window_secs: 0,
                ..Valve::default()
            },
            ..WorkerConfig::default()
        },
        WorkerConfig {
            thresholds: BTreeMap::from([("Dana works at Acme".to_owned(), 1)]),
            ..WorkerConfig::default()
        },
    ] {
        let refused =
            CurationRepo::configure(&store, &alice, Worker::Atomize, &bad, &who, NOW).await;
        assert!(matches!(refused, Err(Error::Validation(_))), "{refused:?}");
    }
    assert_eq!(read(&alice, Worker::Atomize).await.unwrap(), wanted);
    node.shutdown().await;
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct Item {
    item_id: String,
    kind: String,
    subject: String,
    created: i64,
    state: String,
    requested_by: Option<String>,
    resolved_by: Option<String>,
    resolved_at: Option<i64>,
    resolution: Option<String>,
    reason: Option<String>,
    decision_id: Option<String>,
}

async fn items(store: &StoreHandle) -> Vec<Item> {
    store
        .query_consistent(
            "SELECT item_id, kind, subject, created, state, requested_by, resolved_by,
                    resolved_at, resolution, reason, decision_id
             FROM review_item WHERE scope_id = 'scope' ORDER BY item_id",
            vec![],
        )
        .await
        .unwrap()
}

fn item(id: &str, kind: &str) -> Statement {
    Statement::with_params(
        "INSERT INTO review_item (item_id, scope_id, kind, subject, created, state, requested_by)
         VALUES (?1, 'scope', ?2, 'same-subject', 5, 'open', 'sub-alice')",
        vec![Value::from(id), Value::from(kind)],
    )
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct Reference {
    position: i64,
    memory_id: String,
    decision_id: String,
    kind: String,
    created: i64,
}

async fn refs(store: &StoreHandle) -> Vec<Reference> {
    store
        .query_consistent(
            "SELECT rowid AS position, memory_id, decision_id, kind, created
             FROM decision_ref WHERE scope_id = 'scope' ORDER BY rowid",
            vec![],
        )
        .await
        .unwrap()
}

fn reference(decision: &str, kind: &str) -> Statement {
    Statement::with_params(
        "INSERT INTO decision_ref (scope_id, memory_id, decision_id, kind, created)
         VALUES ('scope', 'm-1', ?1, ?2, 5)",
        vec![Value::from(decision), Value::from(kind)],
    )
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct Attached {
    name: String,
    tbl_name: String,
    sql: Option<String>,
}

/// The indexes and triggers of the two rebuilt tables, as declared.
async fn attached(store: &StoreHandle) -> Vec<Attached> {
    store
        .query_consistent(
            "SELECT name, tbl_name, sql FROM sqlite_master
             WHERE type IN ('index', 'trigger') AND tbl_name IN ('review_item', 'decision_ref')
             ORDER BY name",
            vec![],
        )
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d10_the_upgrade_from_version_twenty_keeps_items_references_and_indexes() {
    let fixture = common::open().await;
    let store = fixture.handle();
    let migrations = aicortex_store::migrations();
    let cut = migrations
        .iter()
        .position(|migration| migration.version == CURATION_VERSION)
        .unwrap();
    assert_eq!(migrations[cut - 1].version, 20);
    assert!(!migrations[cut].additive);
    store.migrate(&migrations[..cut]).await.unwrap();
    store
        .txn(vec![
            item("a-open", "quarantine"),
            item("b-open", "contradiction"),
            item("c-override", "gate_override"),
            Statement::new(
                "INSERT INTO review_item VALUES ('d-done', 'scope', 'promotion_request', 'm-1', 6,
                 'resolved', 'sub-alice', 'sub-bob', 9, 'decline', 'not yet', 'dec-1')",
            ),
            Statement::new(
                "INSERT INTO review_item (item_id, scope_id, kind, subject, created, state,
                 resolved_at) VALUES ('e-gone', 'scope', 'quarantine', 'm-2', 7, 'withdrawn', 8)",
            ),
        ])
        .await
        .unwrap();
    let before = items(&store).await;
    assert_eq!(before.len(), 5);
    // Insertion order runs against key order, and a gap is left in the rowids,
    // so a copy that renumbered or resorted them would show.
    let kinds = RefKind::ALL.iter().filter(|kind| **kind != RefKind::Curate);
    let old: Vec<Statement> = kinds
        .enumerate()
        .map(|(index, kind)| reference(&format!("dec-{}", 9 - index), kind.label()))
        .collect();
    assert_eq!(old.len(), 8);
    store.txn(old).await.unwrap();
    let gap = "DELETE FROM decision_ref WHERE scope_id = 'scope' AND decision_id = 'dec-7'";
    store.txn(vec![Statement::new(gap)]).await.unwrap();
    let references = refs(&store).await;
    assert_eq!(references.len(), 7);
    assert!(store.txn(vec![reference("early", "curate")]).await.is_err());
    let schema = attached(&store).await;
    assert_eq!(schema.len(), 4, "{schema:?}");
    let new_kinds = ["near_duplicate", "stale_memory", "held_run"];
    for kind in new_kinds {
        assert!(store.txn(vec![item("early", kind)]).await.is_err());
    }

    let report = store.migrate(migrations).await.unwrap();
    assert_eq!(report.previous, 20);
    assert_eq!(items(&store).await, before);
    assert_eq!(refs(&store).await, references);
    assert_eq!(attached(&store).await, schema);

    for kind in new_kinds {
        store.txn(vec![item(kind, kind)]).await.unwrap();
    }
    // The rebuilt table keeps its closed set and its one-open-item index.
    assert!(store.txn(vec![item("x", "unheard_of")]).await.is_err());
    assert!(store.txn(vec![item("y", "quarantine")]).await.is_err());
    assert_eq!(items(&store).await.len(), 8);
    store.txn(vec![reference("new", "curate")]).await.unwrap();
    assert!(store.txn(vec![reference("x", "unheard_of")]).await.is_err());
    assert!(store.txn(vec![reference("dec-9", "erase")]).await.is_err());
    assert_eq!(refs(&store).await.len(), 8);
    fixture.shutdown().await;
}

const TABLES: [&str; 7] = [
    "curation_worker",
    "curation_budget",
    "curation_position",
    "curation_run",
    "curation_action",
    "curation_held_plan",
    "review_item",
];

/// One row in every curation table, and a review item of each kind.
fn rows_of(scope_id: &ScopeId) -> Vec<Statement> {
    [
        "INSERT INTO curation_worker VALUES (?1, 'enrich', 1, 100, 86400, 20, 25, '{}', 'who', 1)",
        "INSERT INTO curation_budget VALUES (?1, 10, 86400, 1, 1)",
        "INSERT INTO curation_position VALUES (?1, 'enrich', 1, 'm')",
        "INSERT INTO curation_run (run_id, scope_id, worker, state, hold_reason, plan_digest,
             partial, planned_retirements, planned_creations, window_used, valve_limit,
             live_outputs, started, finished)
         VALUES ('r-' || ?1, ?1, 'enrich', 'held', 'empty_result', 'd', 0, 1, 0, 0, 25, 0, 1, 1)",
        "INSERT INTO curation_action (run_id, scope_id, worker, action, subject_kind, subject,
             prior_status, new_status, retires, at)
         VALUES ('r-' || ?1, ?1, 'enrich', 'expire', 'memory', 'm', 'active', 'expired', 1, 1)",
        "INSERT INTO curation_held_plan (run_id, scope_id, worker, plan_digest, state, held)
         VALUES ('r-' || ?1, ?1, 'enrich', 'd', 'open', 1)",
        "INSERT INTO review_item (item_id, scope_id, kind, subject, created, state)
         VALUES ('h-' || ?1, ?1, 'held_run', 's', 1, 'open')",
        "INSERT INTO review_item (item_id, scope_id, kind, subject, created, state)
         VALUES ('n-' || ?1, ?1, 'near_duplicate', 's', 1, 'open')",
        "INSERT INTO review_item (item_id, scope_id, kind, subject, created, state)
         VALUES ('s-' || ?1, ?1, 'stale_memory', 's', 1, 'open')",
        "INSERT INTO review_item (item_id, scope_id, kind, subject, created, state)
         VALUES ('c-' || ?1, ?1, 'contradiction', 's', 1, 'open')",
        "INSERT INTO review_item (item_id, scope_id, kind, subject, created, state)
         VALUES ('p-' || ?1, ?1, 'promotion_request', 's', 1, 'open')",
    ]
    .into_iter()
    .map(|sql| Statement::with_params(sql, vec![Value::from(scope_id)]))
    .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scope_erasure_clears_the_curation_rows_of_that_scope_only() {
    let node = common::node().await;
    let store = node.handle();
    let (alice, bob) = (common::scope("alice"), common::scope("bob"));
    for scope in [&alice, &bob] {
        store.txn(rows_of(&ScopeId::of(scope))).await.unwrap();
    }
    Eraser::new()
        .erase_scope(
            &store,
            &node.ledger,
            &alice,
            &Authority::of(common::sub("alice")).because("subject_request"),
            100,
            NOW,
        )
        .await
        .unwrap();
    for table in TABLES {
        let sql = format!("SELECT COUNT(*) AS count FROM {table} WHERE scope_id = ?1");
        let left = |scope| common::count(&node, &sql, vec![Value::from(&ScopeId::of(scope))]);
        assert_eq!(left(&alice).await, 0, "{table} kept rows");
        assert_ne!(left(&bob).await, 0, "{table} lost another scope's rows");
    }
    node.shutdown().await;
}

/// D-37: the rebuilt review table keeps every item, its indexes and its closed
/// set, and admits the two kinds an enrichment asks with.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d37_the_upgrade_keeps_review_items_and_admits_the_new_kinds() {
    let fixture = common::open().await;
    let store = fixture.handle();
    let migrations = aicortex_store::migrations();
    let cut = migrations
        .iter()
        .position(|migration| migration.version == aicortex_store::REVIEW_KINDS_VERSION)
        .unwrap();
    assert!(!migrations[cut].additive);
    store.migrate(&migrations[..cut]).await.unwrap();
    store
        .txn(vec![
            item("b-open", "held_run"),
            item("a-open", "quarantine"),
            Statement::new(
                "INSERT INTO review_item VALUES ('d-done', 'scope', 'promotion_request', 'm-1', 6,
                 'resolved', 'sub-alice', 'sub-bob', 9, 'decline', 'not yet', 'dec-1')",
            ),
        ])
        .await
        .unwrap();
    let (before, schema) = (items(&store).await, attached(&store).await);
    assert_eq!((before.len(), schema.len()), (3, 4));
    let new_kinds = ["stated_end", "wrong_kind"];
    for kind in new_kinds {
        assert!(store.txn(vec![item("early", kind)]).await.is_err());
    }

    store.migrate(migrations).await.unwrap();
    assert_eq!(items(&store).await, before);
    assert_eq!(attached(&store).await, schema);
    for kind in new_kinds {
        store.txn(vec![item(kind, kind)]).await.unwrap();
    }
    assert!(store.txn(vec![item("x", "unheard_of")]).await.is_err());
    assert!(store.txn(vec![item("y", "quarantine")]).await.is_err());
    fixture.shutdown().await;
}

/// 014 D-26: a contradiction resolved before the upgrade lists the memories its
/// edges name then, and nothing else lists any.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d26_the_upgrade_lists_the_memories_of_a_resolved_contradiction() {
    #[derive(Debug, PartialEq, Deserialize)]
    struct Listed {
        scope_id: String,
        item_id: String,
        memory_id: String,
    }
    let fixture = common::open().await;
    let store = fixture.handle();
    let migrations = aicortex_store::migrations();
    let cut = migrations
        .iter()
        .position(|migration| migration.version == aicortex_store::REVIEW_SOURCE_VERSION)
        .unwrap();
    assert!(!migrations[cut].additive);
    store.migrate(&migrations[..cut]).await.unwrap();
    let mut before = vec![
        Statement::new(
            "INSERT INTO contradiction (contradiction_id, scope_id, edge_a, edge_b, subject,
                predicate, detected) VALUES ('ctd', 'scope', 'e1', 'e2', 's', 'p', 1),
                ('open', 'scope', 'e1', 'e3', 's', 'p', 1)",
        ),
        Statement::new(
            "INSERT INTO edge_source (scope_id, edge_id, memory_id) VALUES
                ('scope', 'e1', 'm-1'), ('scope', 'e2', 'm-1'), ('scope', 'e2', 'm-2'),
                ('scope', 'e3', 'm-3'), ('other', 'e1', 'm-4')",
        ),
        Statement::new(
            "INSERT INTO review_item (item_id, scope_id, kind, subject, created, state)
             VALUES ('waiting', 'scope', 'contradiction', 'open', 1, 'open')",
        ),
    ];
    before.push(Statement::new(
        "INSERT INTO review_item VALUES ('done', 'scope', 'contradiction', 'ctd', 6,
            'resolved', NULL, 'sub-bob', 9, 'keep_edge', 'a reason', 'dec-1')",
    ));
    store.txn(before).await.unwrap();
    store.migrate(migrations).await.unwrap();
    let listed: Vec<Listed> = store
        .query_consistent("SELECT * FROM review_source ORDER BY memory_id", vec![])
        .await
        .unwrap();
    let row = |memory: &str| Listed {
        scope_id: "scope".to_owned(),
        item_id: "done".to_owned(),
        memory_id: memory.to_owned(),
    };
    assert_eq!(listed, [row("m-1"), row("m-2")]);
    fixture.shutdown().await;
}
