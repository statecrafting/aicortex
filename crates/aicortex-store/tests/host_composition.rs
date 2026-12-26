//! What a host meets around the library: its own tables, and a redelivery
//! (spec 053 D-12, D-13).

#![allow(clippy::expect_used, clippy::indexing_slicing, clippy::panic)]

mod common;

use std::collections::BTreeSet;

use aicortex_store::{
    Captured, EmbeddingTarget, Lifecycle, MemoryRepo, host_schema_preflight, migration_set,
    migrations, reserved_schema_names,
};
use aicortex_types::Memory;
use rahi_store::{Migration, MigrationSet, Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::Error;
use serde::Deserialize;

/// A host that already uses three of the library's names, one of them in
/// another letter case, beside a table that collides with nothing.
fn host_app() -> [Migration; 1] {
    [Migration::new(
        1,
        "host vocabulary",
        "CREATE TABLE Predicate_Registry (x TEXT PRIMARY KEY);
         CREATE TABLE host_note (id TEXT PRIMARY KEY, body TEXT);
         CREATE INDEX memory_scope_fingerprint ON host_note (body);
         CREATE VIEW scope AS SELECT id FROM host_note",
    )]
}

#[derive(Debug, Deserialize)]
struct NameRow {
    name: String,
}

/// Every named table, view, and index the store holds.
async fn objects(store: &StoreHandle) -> BTreeSet<String> {
    let rows: Vec<NameRow> = store
        .query_consistent(
            "SELECT name FROM sqlite_master
             WHERE type IN ('table', 'view', 'index') AND name NOT LIKE 'sqlite_%'",
            Vec::new(),
        )
        .await
        .expect("the schema reads");
    rows.into_iter().map(|row| row.name).collect()
}

fn sets() -> [MigrationSet; 3] {
    [
        rahi_store::coordination_set(),
        rahi_store::receipt_set(),
        migration_set().expect("the fixed contract is valid"),
    ]
}

#[derive(Debug, Deserialize)]
struct SourceRow {
    ordinal: i64,
    ingested_at: i64,
}

async fn sources(store: &StoreHandle, memory: &Memory) -> Vec<(i64, i64)> {
    let rows: Vec<SourceRow> = store
        .query_consistent(
            "SELECT ordinal, ingested_at FROM memory_source WHERE memory_id = ?1 ORDER BY ordinal",
            vec![Value::from(memory.id.to_string())],
        )
        .await
        .expect("the source log reads");
    rows.into_iter()
        .map(|row| (row.ordinal, row.ingested_at))
        .collect()
}

/// The host's own statement, sharing the transaction with a capture.
fn host_receipt(id: &str) -> Statement {
    Statement::with_params(
        "INSERT INTO host_receipt (id) VALUES (?1)",
        vec![Value::from(id)],
    )
}

/// Commit one host transaction: a receipt and a B-10 `insert`.
async fn host_insert(store: &StoreHandle, receipt: &str, memory: &Memory) -> Result<(), Error> {
    let embedding = EmbeddingTarget::observe(store).await?;
    let mut txn = TxnBuilder::new();
    txn.push(host_receipt(receipt));
    MemoryRepo::new().insert(
        &mut txn,
        &common::admit(memory),
        &memory.provenance,
        &embedding,
        &common::work(memory),
    )?;
    store.txn(txn.into_statements()).await.map(|_| ())
}

async fn host_store() -> common::Fixture {
    let fixture = common::Fixture::migrated().await;
    fixture
        .handle()
        .txn(vec![Statement::new(
            "CREATE TABLE host_receipt (id TEXT PRIMARY KEY)",
        )])
        .await
        .expect("the host's own table");
    fixture
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_host_insert_logs_the_capture_it_stores() {
    let fixture = host_store().await;
    let store = fixture.handle();
    let memory = common::memory(&common::scope("host"), "one delivery", 1_700_000_000);
    host_insert(&store, "first", &memory)
        .await
        .expect("the host transaction commits");
    assert_eq!(sources(&store, &memory).await, [(0, 1_700_000_000)]);
    fixture.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_preflight_refuses_every_name_the_host_already_uses() {
    let fixture = common::open().await;
    let store = fixture.handle();
    store
        .migrate_sets(&host_app(), &[])
        .await
        .expect("the host's own schema applies");
    let before = objects(&store).await;

    let refusal = host_schema_preflight(&store)
        .await
        .expect_err("the names are the host's");
    assert!(matches!(refusal, Error::Conflict(_)), "{refusal:?}");
    for taken in [
        "table predicate_registry",
        "view scope",
        "index memory_scope_fingerprint",
    ] {
        assert!(refusal.message().contains(taken), "{refusal:?}");
    }
    assert!(!refusal.message().contains("host_note"), "{refusal:?}");
    assert_eq!(objects(&store).await, before, "the preflight only reads");
    fixture.shutdown().await;
}

/// D-12: a migration of the host is not one of ours because it shares a
/// version with one, or a name. Both must be the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_host_migration_is_ours_only_by_version_and_name() {
    let ours = &migrations()[1];
    assert!(ours.sql.contains("EXISTS memory ("), "{}", ours.name);
    let table = "CREATE TABLE memory (x TEXT PRIMARY KEY)";
    let note = "CREATE TABLE host_note (id TEXT)";
    for host in [
        [
            Migration::new(1, "host start", note),
            Migration::new(ours.version, "host vocabulary", table),
        ],
        [
            Migration::new(1, ours.name.clone(), table),
            Migration::new(2, "host start", note),
        ],
    ] {
        let fixture = common::open().await;
        let store = fixture.handle();
        store.migrate(&host).await.expect("the host's own schema");
        let refusal = host_schema_preflight(&store)
            .await
            .expect_err("the table is the host's");
        assert!(refusal.message().contains("table memory."), "{refusal:?}");
        fixture.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_preflight_passes_an_empty_store_and_every_library_history() {
    let fixture = common::open().await;
    let store = fixture.handle();
    host_schema_preflight(&store).await.expect("an empty store");

    // Stopped part of the way, then finished: only what the recorded versions
    // created is the library's.
    let mut partial = sets();
    partial[2].migrations.truncate(12);
    store
        .migrate_sets(&[], &partial)
        .await
        .expect("a prefix applies");
    host_schema_preflight(&store).await.expect("a prefix");
    store
        .txn(vec![Statement::new(
            "CREATE TABLE decision_outbox (x TEXT)",
        )])
        .await
        .expect("a host table under a name a later version creates");
    let refusal = host_schema_preflight(&store)
        .await
        .expect_err("version 18 did not create this table");
    assert!(
        refusal
            .message()
            .contains("did not create them: table decision_outbox."),
        "{refusal:?}"
    );
    store
        .txn(vec![Statement::new("DROP TABLE decision_outbox")])
        .await
        .expect("the host renames its table");
    store
        .migrate_sets(&[], &sets())
        .await
        .expect("the rest applies");
    host_schema_preflight(&store).await.expect("the whole set");
    fixture.shutdown().await;

    let standalone = common::Fixture::migrated_without_model().await;
    host_schema_preflight(&standalone.handle())
        .await
        .expect("the standalone cell's app history");
    standalone.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_reserved_names_are_what_the_library_creates() {
    let fixture = common::open().await;
    let store = fixture.handle();
    let [coordination, receipts, library] = sets();
    store
        .migrate_sets(&[], &[coordination.clone(), receipts.clone()])
        .await
        .expect("the chassis sets apply");
    let chassis = objects(&store).await;
    store
        .migrate_sets(&[], &[coordination, receipts, library])
        .await
        .expect("the library applies");
    let created: BTreeSet<String> = objects(&store)
        .await
        .difference(&chassis)
        .cloned()
        .collect();

    // Names a migration creates and renames before it ends.
    let transient = ["decision_ref_034", "review_item_034"];
    let reserved: BTreeSet<String> = reserved_schema_names()
        .iter()
        .filter(|name| !transient.contains(name))
        .map(|name| (*name).to_owned())
        .collect();
    assert_eq!(reserved, created);
    assert_eq!(
        reserved_schema_names().len(),
        created.len() + transient.len()
    );
    // The preflight compares with names folded to lower case, so a reserved
    // name in another case, or with its quotes, would never match.
    for name in reserved_schema_names() {
        assert!(
            name.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'),
            "{name} is not a plain lowercase name"
        );
    }
    // Tables, views, and indexes share one namespace, compared above. A
    // trigger has its own, which the preflight does not read.
    let triggers: Vec<NameRow> = store
        .query_consistent(
            "SELECT name FROM sqlite_master WHERE type = 'trigger'",
            Vec::new(),
        )
        .await
        .expect("the triggers read");
    assert!(triggers.is_empty(), "{triggers:?}");
    fixture.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_redelivery_through_capture_merges_and_keeps_the_host_transaction() {
    let fixture = host_store().await;
    let store = fixture.handle();
    let scope = common::scope("host");
    let first = common::memory(&scope, "one delivery", 1_700_000_000);
    host_insert(&store, "first", &first)
        .await
        .expect("the first delivery commits");

    let again = common::memory(&scope, "one delivery", 1_700_000_100);
    let mut txn = TxnBuilder::new();
    txn.push(host_receipt("second"));
    let captured = Lifecycle::new()
        .capture(
            &store,
            &mut txn,
            &common::admit(&again),
            &common::work(&again),
        )
        .await
        .expect("the redelivery stages into the host's builder");
    assert_eq!(captured, Captured::Merged(first.id));
    store
        .txn(txn.into_statements())
        .await
        .expect("the redelivery commits with the host's receipt");

    assert_eq!(
        sources(&store, &first).await,
        [(0, 1_700_000_000), (1, 1_700_000_100)],
        "both deliveries are in the source log, the original first"
    );
    fixture.shutdown().await;
}
