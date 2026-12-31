//! Spec 014 B-12: a scope is held to the erasure rules in force.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::collections::BTreeMap;

use aicortex_store::{
    Authority, DERIVATIVES, Eraser, Erasure, KIND_RECONCILE, Lifecycle, ReasonCode, Reconciled,
    ScopeId,
};
use aicortex_types::{Memory, MemoryId, ProjectKey, Scope};
use rahi_store::{Statement, TxnBuilder, Value};
use rahi_types::UnixSeconds;

const WORDS: &str = "the harbour gate code";
const NOW: UnixSeconds = UnixSeconds::new(1_700_000_500);

fn operator() -> Authority {
    Authority::of(common::sub("sub-operator")).because(ReasonCode::ErasureReconcile.label())
}

async fn capture(node: &common::Node, scope: &Scope, text: &str) -> MemoryId {
    let memory: Memory = common::memory(scope, text, 1_700_000_000);
    let (admitted, work) = (common::admit(&memory), common::work(&memory));
    let mut txn = TxnBuilder::new();
    let captured = Lifecycle::new()
        .capture(&node.handle(), &mut txn, &admitted, &work)
        .await
        .unwrap();
    node.handle().txn(txn.into_statements()).await.unwrap();
    captured.id()
}

async fn erase(node: &common::Node, scope: &Scope, id: MemoryId, cascade: bool) {
    let authority = Authority::of(scope.owner.clone());
    let mut erasure = Erasure::new(scope, id, &authority, NOW);
    erasure.cascade = cascade;
    Eraser::new()
        .erase(&node.handle(), &node.ledger, &erasure)
        .await
        .unwrap();
}

/// Insert a row, filling each column that needs a value and was given none.
async fn put(node: &common::Node, table: &str, given: &[(&str, &str)]) {
    #[derive(serde::Deserialize)]
    struct Column {
        name: String,
        kind: String,
    }
    let columns: Vec<Column> = node
        .handle()
        .query_consistent(
            "SELECT name, type AS kind FROM pragma_table_info(?1)
             WHERE (\"notnull\" = 1 OR pk > 0) AND dflt_value IS NULL",
            vec![Value::from(table)],
        )
        .await
        .unwrap();
    let mut row: BTreeMap<String, Value> = given
        .iter()
        .map(|(name, value)| ((*name).to_owned(), Value::from(*value)))
        .collect();
    for column in columns {
        row.entry(column.name)
            .or_insert(match column.kind.as_str() {
                "INTEGER" => Value::Integer(1),
                "BLOB" => Value::Blob(vec![0; 4]),
                _ => Value::from(format!("filled-{}", MemoryId::now_v7())),
            });
    }
    let names: Vec<_> = row.keys().cloned().collect();
    let slots: Vec<_> = (1..=row.len()).map(|at| format!("?{at}")).collect();
    let sql = format!(
        "INSERT INTO {table} ({}) VALUES ({})",
        names.join(", "),
        slots.join(", ")
    );
    node.handle()
        .txn(vec![Statement::with_params(
            sql,
            row.into_values().collect::<Vec<_>>(),
        )])
        .await
        .unwrap_or_else(|error| panic!("{table}: {error}"));
}

async fn count(node: &common::Node, sql: &str) -> u64 {
    common::count(node, sql, vec![]).await
}

/// One scope with a row of every kind a run looks for, and beside each the
/// same row of a memory that lives.
struct Seeded {
    scope: Scope,
    live: MemoryId,
    late: MemoryId,
    one: MemoryId,
    top: MemoryId,
}

async fn seed(node: &common::Node, name: &str) -> Seeded {
    let scope = common::scope(name);
    let scope_id = ScopeId::of(&scope);
    let s = scope_id.as_str();
    let live = capture(node, &scope, &format!("{WORDS}, live")).await;
    let late = capture(node, &scope, &format!("{WORDS}, late")).await;
    let kept = capture(node, &scope, &format!("{WORDS}, derived")).await;
    let one = capture(node, &scope, &format!("{WORDS}, one")).await;
    let top = capture(node, &scope, &format!("{WORDS}, top")).await;
    erase(node, &scope, one, false).await;
    erase(node, &scope, top, true).await;

    let (one_id, top_id, live_id) = (one.to_string(), top.to_string(), live.to_string());
    for (child, parent) in [(late, &top_id), (kept, &one_id)] {
        let child = child.to_string();
        let row = [
            ("scope_id", s),
            ("memory_id", &child),
            ("parent_id", parent),
        ];
        put(node, "memory_derivation", &row).await;
    }
    for id in [&one_id, &live_id] {
        let (key, chunk) = (format!("key-{id}"), format!("chunk-{id}"));
        let row = [
            ("scope_id", s),
            ("memory_id", id.as_str()),
            ("key_id", &key),
        ];
        put(node, "decision_key", &row).await;
        // In this order a chunk precedes its embedding.
        for derivative in DERIVATIVES.iter().rev() {
            // Those two name the memory as a child, and the capture wrote it.
            if id == &live_id && derivative.table == "provenance" {
                continue;
            }
            let mut row = vec![
                (derivative.scope_column, s),
                (derivative.memory_column, id.as_str()),
            ];
            row.extend(match derivative.table {
                "gate_override" => vec![("key_id", key.as_str())],
                "chunk" => vec![("chunk_id", chunk.as_str())],
                "chunk_token" => vec![("chunk_id", chunk.as_str()), ("token", "harbour")],
                _ => vec![],
            });
            put(node, derivative.table, &row).await;
        }
        for table in ["ingest_item", "embedding_pass_marker"] {
            put(node, table, &[("scope_id", s), ("memory_id", id)]).await;
        }
        let row = [("scope_id", s), ("kind", "memories"), ("local_id", id)];
        put(node, "import_map", &row).await;
        let document = format!("{{\"cites\":\"{id}\",\"value\":\"{WORDS}\"}}");
        let proposal = format!("proposal-{id}");
        let row = [
            ("scope_id", s),
            ("proposal_id", &proposal),
            ("document", &document),
        ];
        put(node, "claim_proposal", &row).await;
        let row = [
            ("scope_id", s),
            ("proposal_id", &proposal),
            ("evidence", WORDS),
        ];
        put(node, "claim_admission", &row).await;
    }
    // Traces: one that an older binary stored, one of those that names a memory
    // in its delivery report alone, one that is listed, and one that names the
    // live memory alone.
    for (tag, listed, ids, sent) in [
        ("old", "0", vec![&one_id, &top_id], vec![&one_id]),
        ("sent", "0", vec![], vec![&top_id]),
        ("new", "1", vec![&one_id], vec![&one_id]),
        ("live", "1", vec![&live_id], vec![&live_id]),
    ] {
        let trace = format!("trace-{tag}-{s}");
        let row = [
            ("scope_id", s),
            ("trace_id", &trace),
            ("trace", &trace_of(&ids)),
            ("delivery", &trace_of(&sent)),
            ("listed", listed),
        ];
        put(node, "recall_trace", &row).await;
        for id in ids.iter().filter(|_| listed == "1") {
            let row = [("scope_id", s), ("trace_id", &trace), ("memory_id", id)];
            put(node, "recall_trace_memory", &row).await;
        }
    }
    // Both postings are counted in the text index.
    node.handle()
        .txn(vec![Statement::with_params(
            "INSERT INTO token_df (scope_id, model_revision, token, df, cf)
             VALUES (?1, 1, 'harbour', 2, 2)",
            vec![Value::from(s)],
        )])
        .await
        .unwrap();
    // Claims: of the memory erased alone, of the cascade, and of the live one.
    for (seq, id) in [("1", &one_id), ("2", &top_id), ("3", &live_id)] {
        let claim = format!("claim-{id}");
        let row = [
            ("scope_id", s),
            ("claim_id", &claim),
            ("claim", WORDS),
            ("tx_seq", seq),
            ("origin_erased", "0"),
            ("erased", "0"),
        ];
        put(node, "claim_history", &row).await;
        let row = [
            ("scope_id", s),
            ("claim_id", &claim),
            ("source_memory_id", id),
        ];
        put(node, "claim_source", &row).await;
        let row = [
            ("scope_id", s),
            ("from_claim_id", &claim),
            ("document", WORDS),
        ];
        put(node, "claim_relation", &row).await;
        // Both name the memory twice over: as what the claim cites, and in
        // what they say. Each is one row, and counted once.
        let evidence = format!("{WORDS}, from {id}");
        let row = [
            ("scope_id", s),
            ("claim_id", &claim),
            ("evidence", &evidence),
        ];
        put(node, "claim_admission", &row).await;
        let document =
            format!("{{\"reason\":\"{WORDS}\",\"provenance\":{{\"derived_from\":[\"{id}\"]}}}}");
        let row = [
            ("scope_id", s),
            ("target_claim_id", &claim),
            ("document", &document),
        ];
        put(node, "claim_retraction", &row).await;
        // A retraction of some other claim, that cites the memory.
        let document = format!(
            "{{\"reason\":\"{WORDS}\",\"provenance\":{{\"source\":{{\"system\":\"note\"}},
              \"captured_at\":1,\"ingested_at\":1,\"derived_from\":[\"{id}\"]}}}}"
        );
        let other = format!("other-{id}");
        let row = [
            ("scope_id", s),
            ("target_claim_id", &other),
            ("document", &document),
        ];
        put(node, "claim_retraction", &row).await;
    }
    // A retraction that cites the cascade and holds no words any more.
    let document = format!(
        "{{\"reason\":\"\",\"provenance\":{{\"source\":{{\"system\":\"erased\"}},
          \"derived_from\":[\"{top_id}\"]}}}}"
    );
    let row = [("scope_id", s), ("document", &document)];
    put(node, "claim_retraction", &row).await;
    // An edge without a source, one whose source is erased, one that keeps its
    // source, and a contradiction of each, with what the reviewer wrote.
    for (tag, source) in [
        ("lost", None),
        ("stale", Some(&one_id)),
        ("held", Some(&live_id)),
    ] {
        let edge = format!("edge-{tag}-{s}");
        let row = [
            ("scope_id", s),
            ("edge_id", &edge),
            ("object_literal", WORDS),
            ("status", "active"),
        ];
        put(node, "edge", &row).await;
        if let Some(id) = source {
            let row = [("scope_id", s), ("edge_id", &edge), ("memory_id", id)];
            put(node, "edge_source", &row).await;
        }
        let (conflict, item) = (format!("conflict-{tag}-{s}"), format!("item-{tag}-{s}"));
        let row = [
            ("scope_id", s),
            ("contradiction_id", &conflict),
            ("edge_a", &edge),
            ("edge_b", &edge),
        ];
        put(node, "contradiction", &row).await;
        let row = [
            ("scope_id", s),
            ("item_id", &item),
            ("subject", &conflict),
            ("kind", "contradiction"),
            ("state", "resolved"),
            ("resolved_by", "sub-reviewer"),
            ("resolved_at", "1"),
            ("resolution", "kept"),
            ("decision_id", "decision-of-the-review"),
            ("reason", WORDS),
        ];
        put(node, "review_item", &row).await;
        if let Some(id) = source {
            let row = [("scope_id", s), ("item_id", &item), ("memory_id", id)];
            put(node, "review_source", &row).await;
        }
    }
    Seeded {
        scope,
        live,
        late,
        one,
        top,
    }
}

/// A document that names `ids` where a recall trace does.
fn trace_of(ids: &[&String]) -> String {
    let fused: Vec<_> = ids
        .iter()
        .map(|id| serde_json::json!({ "memory_id": id, "score": 0.5 }))
        .collect();
    let priors: BTreeMap<_, _> = ids.iter().map(|id| (id.as_str(), 1.0)).collect();
    serde_json::json!({ "fused": fused, "priors": priors }).to_string()
}

/// What the seed holds for a run to change.
fn expected() -> BTreeMap<&'static str, u64> {
    BTreeMap::from([
        ("claim_admissions", 3),
        ("claim_relations", 1),
        ("claim_retractions", 2),
        ("claims_erased", 1),
        ("claims_marked", 1),
        ("derivative_rows", DERIVATIVES.len() as u64 + 1),
        ("digest_keys", 1),
        ("edges_marked", 2),
        ("entity_vectors", 0),
        ("import_mappings", 1),
        ("memories_marked", 2),
        ("names", 0),
        ("pass_markers", 1),
        ("proposals", 1),
        ("recall_traces", 3),
        ("review_reasons", 2),
        ("scope_names", 0),
        ("source_mappings", 1),
    ])
}

async fn dry(node: &common::Node, scope: &Scope) -> Reconciled {
    Eraser::new()
        .reconcile_dry_run(&node.handle(), ScopeId::of(scope).as_str(), false)
        .await
        .unwrap()
}

async fn run(node: &common::Node, scope: &Scope) -> Result<Reconciled, rahi_types::Error> {
    Eraser::new()
        .reconcile(
            &node.handle(),
            ScopeId::of(scope).as_str(),
            &operator(),
            false,
            NOW,
        )
        .await
}

/// Every row of every table of a scope, as text.
async fn snapshot(node: &common::Node, scope: &Scope) -> BTreeMap<String, Vec<String>> {
    #[derive(serde::Deserialize)]
    struct Name {
        name: String,
        columns: String,
    }
    #[derive(serde::Deserialize)]
    struct Row {
        row: String,
    }
    let tables: Vec<Name> = node
        .handle()
        .query_consistent(
            "SELECT m.name AS name, group_concat('quote(\"' || c.name || '\")', '||') AS columns
             FROM sqlite_master m, pragma_table_info(m.name) c WHERE m.type = 'table'
             GROUP BY m.name HAVING SUM(c.name = 'scope_id') = 1",
            vec![],
        )
        .await
        .unwrap();
    let mut held = BTreeMap::new();
    for Name { name, columns } in tables {
        let rows: Vec<Row> = node
            .handle()
            .query_consistent(
                format!("SELECT {columns} AS row FROM {name} WHERE scope_id = ?1 ORDER BY 1"),
                vec![Value::from(&ScopeId::of(scope))],
            )
            .await
            .unwrap();
        held.insert(name, rows.into_iter().map(|row| row.row).collect());
    }
    held
}

/// B-12: the dry run says what the run then does, each part once; what lives
/// stays; and there is nothing for a second run.
#[tokio::test(flavor = "multi_thread")]
async fn b12_a_run_does_what_the_dry_run_counted_and_a_second_finds_nothing() {
    let node = common::node().await;
    let seeded = seed(&node, "sub-ada").await;
    let other = seed(&node, "sub-brin").await;
    // A row of the other scope that names a memory of this one is not reached.
    let elsewhere = ScopeId::of(&other.scope);
    let one = seeded.one.to_string();
    let row = [("scope_id", elsewhere.as_str()), ("memory_id", &one)];
    put(&node, "mention", &row).await;
    let (before, untouched) = (
        snapshot(&node, &seeded.scope).await,
        snapshot(&node, &other.scope).await,
    );

    let said = dry(&node, &seeded.scope).await;
    assert_eq!(said.counts, expected());
    assert_eq!((said.remaining, said.decision.is_none()), (1, true));
    assert_eq!(snapshot(&node, &seeded.scope).await, before, "a dry run");

    let done = run(&node, &seeded.scope).await.unwrap();
    assert_eq!((&done.counts, done.remaining), (&said.counts, 1));
    let decision = done.decision.clone().unwrap();
    assert_eq!(snapshot(&node, &other.scope).await, untouched);

    // No memory was erased, and what belongs to the live one is as it was.
    let after = snapshot(&node, &seeded.scope).await;
    let live = seeded.live.to_string();
    for (table, rows) in &before {
        for row in rows.iter().filter(|row| row.contains(&live)) {
            assert!(after.get(table).unwrap().contains(row), "{table}: {row}");
        }
    }
    let late = format!(
        "SELECT COUNT(*) AS count FROM memory WHERE id = '{}' AND origin_erased = 1
            AND status <> 'erased'",
        seeded.late
    );
    assert_eq!(count(&node, &late).await, 1);
    let scope_id = ScopeId::of(&seeded.scope);
    let by_cascade = format!(
        "SELECT COUNT(*) AS count FROM import_erased WHERE scope_id = '{scope_id}'
            AND cascaded_by IS NOT NULL"
    );
    assert_eq!(count(&node, &by_cascade).await, 0);

    for gone in [&one, &seeded.top.to_string()] {
        let named = format!(
            "SELECT COUNT(*) AS count FROM recall_trace WHERE scope_id = '{scope_id}'
                AND instr(trace || delivery, '{gone}') > 0"
        );
        assert_eq!(count(&node, &named).await, 0);
    }
    let sources = format!("SELECT COUNT(*) AS count FROM review_source WHERE memory_id = '{one}'");
    assert_eq!(count(&node, &sources).await, 0);
    let indexed = format!(
        "SELECT COUNT(*) AS count FROM token_df WHERE scope_id = '{scope_id}'
            AND df = 1 AND cf = 1"
    );
    assert_eq!(
        count(&node, &indexed).await,
        1,
        "the live posting is counted"
    );

    let again = run(&node, &seeded.scope).await.unwrap();
    assert!(again.is_clean() && again.decision.is_none(), "{again:?}");
    assert_eq!(again.remaining, 1, "its owner has not erased it");
    assert_eq!(snapshot(&node, &seeded.scope).await, after);

    // One Decision: who asked, the scope's id and the counts. No id of a
    // memory, no word, and not who owns the scope.
    let decisions: Vec<_> = after
        .get("decision_outbox")
        .unwrap()
        .iter()
        .filter(|row| row.contains(KIND_RECONCILE))
        .collect();
    let [record] = decisions.as_slice() else {
        panic!("{decisions:?}")
    };
    assert!(record.contains(decision.as_str()) && record.contains("sub-operator"));
    assert!(record.contains("\"derivative_rows\":"), "{record}");
    assert!(!record.contains("derivatives_marked"), "{record}");
    for private in [WORDS, "sub-ada", &live, &seeded.top.to_string()] {
        assert!(!record.contains(private), "{private}: {record}");
    }
    node.shutdown().await;
}

/// B-12: an import's mapping that a cascade covers keeps the Decision of that
/// cascade, as the cascade itself records it (042 D-36).
#[tokio::test(flavor = "multi_thread")]
async fn b12_a_mapping_of_a_cascaded_memory_names_the_cascade() {
    let node = common::node().await;
    let seeded = seed(&node, "sub-ada").await;
    let scope_id = ScopeId::of(&seeded.scope);
    let top = seeded.top.to_string();
    let row = [
        ("scope_id", scope_id.as_str()),
        ("kind", "memories"),
        ("local_id", &top),
        ("marker", "top"),
    ];
    put(&node, "import_map", &row).await;
    let done = run(&node, &seeded.scope).await.unwrap();
    assert_eq!(done.counts.get("import_mappings"), Some(&2));
    let named = format!(
        "SELECT COUNT(*) AS count FROM import_erased WHERE marker = 'top'
            AND cascaded_by = 'memory.erase-{top}'"
    );
    assert_eq!(count(&node, &named).await, 1);
    node.shutdown().await;
}

/// Edges that no memory states, which a run marks.
async fn put_edges(node: &common::Node, scope_id: &ScopeId, total: u64) {
    for number in 0..total {
        let edge = format!("edge-{number}");
        let row = [
            ("scope_id", scope_id.as_str()),
            ("edge_id", &edge),
            ("object_literal", WORDS),
            ("status", "active"),
        ];
        put(node, "edge", &row).await;
    }
}

/// A run, or a panic when it does not end.
async fn run_that_ends(
    node: &common::Node,
    scope: &Scope,
) -> Result<Reconciled, rahi_types::Error> {
    tokio::time::timeout(std::time::Duration::from_secs(60), run(node, scope))
        .await
        .expect("the run does not end")
}

/// B-12: more rows than one transaction covers.
#[tokio::test(flavor = "multi_thread")]
async fn b12_a_run_takes_as_many_transactions_as_it_needs() {
    let node = common::node().await;
    let scope = common::scope("sub-ada");
    let scope_id = ScopeId::of(&scope);
    let total = u64::from(aicortex_store::RECONCILE_BATCH) + 3;
    put_edges(&node, &scope_id, total).await;
    let done = run(&node, &scope).await.unwrap();
    assert_eq!(done.counts.get("edges_marked"), Some(&total));
    assert!(dry(&node, &scope).await.is_clean());
    node.shutdown().await;
}

/// D-38: a step whose rows another run took first ends nothing. The trigger is
/// that run: it marks the first batch after the step chose it and before the
/// step writes.
#[tokio::test(flavor = "multi_thread")]
async fn d38_a_step_that_comes_too_late_does_not_end_its_part() {
    let node = common::node().await;
    let scope = common::scope("sub-ada");
    let batch = aicortex_store::RECONCILE_BATCH;
    put_edges(&node, &ScopeId::of(&scope), u64::from(batch) + 3).await;
    let trigger = format!(
        "CREATE TRIGGER other_run AFTER UPDATE OF ready ON erasure_receipt
         WHEN NOT EXISTS (SELECT 1 FROM edge WHERE status = 'origin_erased') BEGIN
            UPDATE edge SET status = 'origin_erased', object_literal = ''
            WHERE edge_id IN (SELECT edge_id FROM edge ORDER BY edge_id LIMIT {batch}); END"
    );
    let trigger = vec![Statement::new(trigger)];
    node.handle().txn(trigger).await.unwrap();
    let done = run_that_ends(&node, &scope).await.unwrap();
    assert_eq!(done.counts.get("edges_marked"), Some(&3));
    let left = dry(&node, &scope).await;
    assert!(left.is_clean(), "{left:?}");
    node.shutdown().await;
}

/// D-38: a run whose writes do not last ends with an error, and the next one
/// goes on under its Decision.
#[tokio::test(flavor = "multi_thread")]
async fn d38_a_run_that_makes_no_progress_ends() {
    let node = common::node().await;
    let scope = common::scope("sub-ada");
    put_edges(&node, &ScopeId::of(&scope), 2).await;
    let trigger = "CREATE TRIGGER undo AFTER UPDATE OF status ON edge BEGIN
        UPDATE edge SET status = OLD.status WHERE edge_id = OLD.edge_id; END";
    let trigger = vec![Statement::new(trigger)];
    node.handle().txn(trigger).await.unwrap();
    let kinds = format!(
        "SELECT COUNT(*) AS count FROM decision_outbox
            WHERE instr(decision, '{KIND_RECONCILE}') > 0"
    );
    for _ in 0..2 {
        let error = run_that_ends(&node, &scope).await.unwrap_err();
        assert!(matches!(error, rahi_types::Error::Integrity(_)), "{error}");
        assert!(error.message().contains("edges_marked"), "{error}");
        assert!(!error.message().contains("edge-"), "no id: {error}");
        assert_eq!(count(&node, &kinds).await, 0, "it is unfinished");
    }

    let healed = vec![Statement::new("DROP TRIGGER undo")];
    node.handle().txn(healed).await.unwrap();
    let done = run_that_ends(&node, &scope).await.unwrap();
    // Two edges, and the five writes of them in each of two calls.
    assert_eq!(done.counts.get("edges_marked"), Some(&22));
    assert_eq!(count(&node, &kinds).await, 1);
    assert!(dry(&node, &scope).await.is_clean());
    node.shutdown().await;
}

/// D-38: rows that a part finds and leaves as they are end it, without an error.
#[tokio::test(flavor = "multi_thread")]
async fn d38_rows_a_part_leaves_end_it() {
    let node = common::node().await;
    let scope = common::scope("sub-ada");
    put_edges(&node, &ScopeId::of(&scope), 2).await;
    let trigger = "CREATE TRIGGER leave BEFORE UPDATE OF status ON edge
        WHEN OLD.edge_id = 'edge-0' BEGIN SELECT RAISE(IGNORE); END";
    let trigger = vec![Statement::new(trigger)];
    node.handle().txn(trigger).await.unwrap();
    let done = run_that_ends(&node, &scope).await.unwrap();
    assert_eq!(done.counts.get("edges_marked"), Some(&1));
    let left = dry(&node, &scope).await;
    assert_eq!(left.counts.get("edges_marked"), Some(&1));
    node.shutdown().await;
}

/// D-38: rows that come back a few times are no reason to stop, also when each
/// batch has some.
#[tokio::test(flavor = "multi_thread")]
async fn d38_rows_that_come_back_do_not_stop_a_run() {
    let node = common::node().await;
    let scope = common::scope("sub-ada");
    let total = u64::from(aicortex_store::RECONCILE_BATCH) + 1;
    put_edges(&node, &ScopeId::of(&scope), total).await;
    let back = [
        "CREATE TABLE came_back (at INTEGER PRIMARY KEY, edge_id TEXT NOT NULL)",
        "CREATE TRIGGER back AFTER UPDATE OF status ON edge
            WHEN (SELECT COUNT(*) FROM came_back WHERE edge_id = OLD.edge_id) < 3 BEGIN
            INSERT INTO came_back (edge_id) VALUES (OLD.edge_id);
            UPDATE edge SET status = OLD.status WHERE edge_id = OLD.edge_id; END",
    ];
    let back = back.into_iter().map(Statement::new).collect();
    node.handle().txn(back).await.unwrap();
    let done = run_that_ends(&node, &scope).await.unwrap();
    assert_eq!(done.counts.get("edges_marked"), Some(&(4 * total)));
    assert!(dry(&node, &scope).await.is_clean());
    node.shutdown().await;
}

/// B-12: a run that stopped is asked for again, goes on, and is one Decision
/// that counts both halves.
#[tokio::test(flavor = "multi_thread")]
async fn b12_an_interrupted_run_goes_on_under_its_decision() {
    let node = common::node().await;
    let seeded = seed(&node, "sub-ada").await;
    let trigger = "CREATE TRIGGER stop BEFORE DELETE ON provenance BEGIN
        SELECT RAISE(ABORT, 'stopped'); END";
    node.handle()
        .txn(vec![Statement::new(trigger)])
        .await
        .unwrap();
    run(&node, &seeded.scope).await.unwrap_err();
    let left = dry(&node, &seeded.scope).await;
    assert_eq!(left.counts.get("proposals"), Some(&0), "{left:?}");
    assert!(!left.is_clean());
    let kinds = format!(
        "SELECT COUNT(*) AS count FROM decision_outbox
            WHERE instr(decision, '{KIND_RECONCILE}') > 0"
    );
    assert_eq!(count(&node, &kinds).await, 0, "not while it is unfinished");

    node.handle()
        .txn(vec![Statement::new("DROP TRIGGER stop")])
        .await
        .unwrap();
    let done = run(&node, &seeded.scope).await.unwrap();
    assert_eq!(done.counts, expected());
    assert_eq!(count(&node, &kinds).await, 1);
    node.shutdown().await;
}

/// B-12 and B-9: a run and an erasure of the scope never work at once.
#[tokio::test(flavor = "multi_thread")]
async fn b12_a_run_waits_for_the_lease_of_a_scope_erasure() {
    let node = common::node().await;
    let seeded = seed(&node, "sub-ada").await;
    let scope_id = ScopeId::of(&seeded.scope);
    let lease = node
        .handle()
        .lease(&aicortex_store::erasure_lease_key(&scope_id))
        .await
        .unwrap();
    let (store, id) = (node.handle(), scope_id.clone());
    let waiting = tokio::spawn(async move {
        Eraser::new()
            .reconcile(&store, id.as_str(), &operator(), false, NOW)
            .await
    });
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    assert!(!waiting.is_finished());
    assert!(!dry(&node, &seeded.scope).await.is_clean());
    lease.release().await;
    waiting.await.unwrap().unwrap();

    // Both at once: each ends, and nothing is left for either.
    let other = seed(&node, "sub-brin").await;
    let authority = Authority::of(other.scope.owner.clone());
    let (store, eraser) = (node.handle(), Eraser::new());
    let (erased, held) = tokio::join!(
        eraser.erase_scope(&store, &node.ledger, &other.scope, &authority, 100, NOW),
        run(&node, &other.scope)
    );
    erased.unwrap();
    held.unwrap();
    let after = dry(&node, &other.scope).await;
    assert!(after.is_clean() && after.remaining == 0, "{after:?}");
    node.shutdown().await;
}

/// B-12: a scope that does not exist answers as one with nothing to do.
#[tokio::test(flavor = "multi_thread")]
async fn b12_an_unknown_scope_answers_as_a_clean_one() {
    let node = common::node().await;
    let (known, unknown) = (common::scope("sub-ada"), common::scope("sub-nobody"));
    let id = capture(&node, &known, WORDS).await;
    erase(&node, &known, id, false).await;
    let clean = run(&node, &known).await.unwrap();
    assert!(clean.is_clean() && clean.decision.is_none(), "{clean:?}");
    assert_eq!(run(&node, &unknown).await.unwrap(), clean);
    assert_eq!(dry(&node, &unknown).await, clean);
    node.shutdown().await;
}

/// 017 B-11: in such a run a name goes when no remaining memory states it, and
/// the entity takes the name most of them state. An entity's vector goes only
/// when that is asked for.
#[tokio::test(flavor = "multi_thread")]
async fn b12_names_and_vectors() {
    let node = common::node().await;
    let scope = common::scope("sub-ada");
    let scope_id = ScopeId::of(&scope);
    let s = scope_id.as_str();
    let live = capture(&node, &scope, "Dana met Bea").await.to_string();
    let entities = [
        ("dana", "Dana Whitfield", &["Dana Whitfield", "Dana"][..]),
        ("quinn", "Quinn", &["Quinn"][..]),
        // Shown under a name that is not among its names.
        ("bea", "Beatrice", &["Bea"][..]),
    ];
    for (id, canonical, aliases) in entities {
        let row = [
            ("scope_id", s),
            ("entity_id", id),
            ("kind", "person"),
            ("canonical", canonical),
            ("vector", "0000"),
        ];
        put(&node, "entity", &row).await;
        for alias in aliases {
            let row = [("scope_id", s), ("entity_id", id), ("alias", alias)];
            put(&node, "entity_alias", &row).await;
        }
    }
    for (entity, start, end) in [("dana", "0", "4"), ("bea", "9", "12")] {
        let row = [
            ("scope_id", s),
            ("memory_id", live.as_str()),
            ("entity_id", entity),
            ("byte_start", start),
            ("byte_end", end),
        ];
        put(&node, "mention", &row).await;
    }
    let before = snapshot(&node, &scope).await;
    let untouched = run(&node, &scope).await.unwrap();
    assert!(untouched.is_clean(), "nothing was erased: {untouched:?}");
    assert_eq!(snapshot(&node, &scope).await, before);

    let gone = capture(&node, &scope, "Dana Whitfield met Quinn").await;
    erase(&node, &scope, gone, false).await;
    let said = dry(&node, &scope).await;
    // Two names no memory states, and one entity to name again.
    assert_eq!(said.counts.get("names"), Some(&3), "{said:?}");
    assert_eq!(said.counts.get("entity_vectors"), Some(&0));
    assert_eq!(said.entity_vectors, 3);

    let done = run(&node, &scope).await.unwrap();
    assert_eq!((&done.counts, done.entity_vectors), (&said.counts, 3));
    for (id, name) in [("dana", "Dana"), ("quinn", ""), ("bea", "Bea")] {
        let named = format!(
            "SELECT COUNT(*) AS count FROM entity WHERE entity_id = '{id}'
                AND canonical = '{name}' AND vector IS NOT NULL"
        );
        assert_eq!(count(&node, &named).await, 1, "{id}");
    }
    let names = "SELECT COUNT(*) AS count FROM entity_alias WHERE alias IN ('Dana', 'Bea')";
    assert_eq!(count(&node, names).await, 2);
    let names = "SELECT COUNT(*) AS count FROM entity_alias";
    assert_eq!(count(&node, names).await, 2);
    assert!(run(&node, &scope).await.unwrap().is_clean());

    let (store, eraser) = (node.handle(), Eraser::new());
    let said = eraser.reconcile_dry_run(&store, s, true).await.unwrap();
    assert_eq!(said.counts.get("entity_vectors"), Some(&3));
    let done = eraser
        .reconcile(&store, s, &operator(), true, NOW)
        .await
        .unwrap();
    assert_eq!((&done.counts, done.entity_vectors), (&said.counts, 0));
    let left = "SELECT COUNT(*) AS count FROM entity WHERE COALESCE(vector, vector_model,
        vector_revision, vector_dims, vector_normalized) IS NOT NULL";
    assert_eq!(count(&node, left).await, 0);
    node.shutdown().await;
}

/// D-24 and D-37: a run takes the owner's name out of a scope whose erasure is
/// finished and that nothing was written to since, and out of no other.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b12_an_erased_and_empty_scope_keeps_no_name() {
    let node = common::node().await;
    let store = node.handle();
    let owner = common::sub("quillfeather");
    let project = ProjectKey::new("ambergris-almanac").unwrap();
    let scope = Scope::project(owner.clone(), project);
    let scope_id = ScopeId::of(&scope);
    let s = scope_id.as_str();
    let one = capture(&node, &scope, &format!("{WORDS}, one")).await;
    let two = capture(&node, &scope, &format!("{WORDS}, two")).await;
    let (one_id, two_id) = (one.to_string(), two.to_string());
    erase(&node, &scope, one, false).await;
    let exec = async |sql: &str| {
        store
            .execute(sql.to_owned(), vec![Value::from(s)])
            .await
            .unwrap();
    };
    // Every row as it is while the scope is in use.
    let name_all = async || {
        let kept = serde_json::to_string(&scope).unwrap();
        for sql in [
            "UPDATE scope SET owner = 'quillfeather', key = 'ambergris-almanac'
                WHERE scope_id = ?1"
                .to_owned(),
            format!(
                "UPDATE memory SET record = json_set(record, '$.scope', json('{kept}'))
                    WHERE scope_id = ?1"
            ),
            "UPDATE erasure_receipt SET delivered = 1, decision = json_set(decision,
                '$.payload.scope', 'quillfeather/project/ambergris-almanac')
                WHERE scope_id = ?1 AND target NOT IN ('', 'reconcile')"
                .to_owned(),
        ] {
            exec(&sql).await;
        }
        for (row_id, id) in [("901", &one_id), ("902", &two_id)] {
            let row = [
                ("id", row_id),
                ("kind", "memory"),
                ("name", id),
                ("tenant", "quillfeather"),
            ];
            put(&node, "outbox", &row).await;
        }
        let row = [
            ("scope_id", s),
            ("memory_id", &one_id),
            ("promoted_by", "quillfeather"),
        ];
        put(&node, "promotion", &row).await;
    };
    exec("DELETE FROM outbox WHERE ?1 <> ''").await;
    name_all().await;
    exec("DELETE FROM outbox WHERE ?1 <> ''").await;
    exec("DELETE FROM promotion WHERE scope_id = ?1").await;
    let names = |said: &Reconciled| said.counts.get("scope_names").copied();
    assert_eq!(names(&dry(&node, &scope).await), Some(0), "one lives");

    let all = async || {
        let by = Authority::of(owner.clone()).because("subject_request");
        Eraser::new()
            .erase_scope(&store, &node.ledger, &scope, &by, 100, NOW)
            .await
            .unwrap()
    };
    let erased = all().await;
    let clean = snapshot(&node, &scope).await;
    let said = dry(&node, &scope).await;
    assert!(said.is_clean(), "an erasure leaves nothing: {said:?}");

    // Written to since: nothing of it changes.
    name_all().await;
    let setting = "INSERT INTO query_capture_setting
        (scope_id, enabled, retention_days, updated_by, updated) VALUES (?1, 0, 1, 'x', 1)";
    exec(setting).await;
    let before = snapshot(&node, &scope).await;
    assert_eq!(names(&dry(&node, &scope).await), Some(0));
    run(&node, &scope).await.unwrap();
    assert_eq!(snapshot(&node, &scope).await, before);
    exec("DELETE FROM query_capture_setting WHERE scope_id = ?1").await;
    // Nor while the erasure is not finished.
    exec("UPDATE erasure_receipt SET ready = 0 WHERE scope_id = ?1 AND target = ''").await;
    assert_eq!(names(&dry(&node, &scope).await), Some(0));
    exec("UPDATE erasure_receipt SET ready = 1 WHERE scope_id = ?1 AND target = ''").await;

    // What a run removes itself, and a trace, are no writing to the scope.
    let digest = [
        ("scope_id", s),
        ("memory_id", &one_id),
        ("key_id", "key-one"),
    ];
    put(&node, "decision_key", &digest).await;
    for table in ["ingest_item", "embedding_pass_marker"] {
        put(&node, table, &[("scope_id", s), ("memory_id", &one_id)]).await;
    }
    let trace = [("scope_id", s), ("trace_id", "trace-a"), ("trace", "{}")];
    put(&node, "recall_trace", &trace).await;
    let said = dry(&node, &scope).await;
    // Two tombstones, a receipt, two notices, a promotion and the row.
    assert_eq!(names(&said), Some(7));
    let done = run(&node, &scope).await.unwrap();
    assert_eq!(done.counts, said.counts);
    assert!(dry(&node, &scope).await.is_clean());
    exec("DELETE FROM recall_trace WHERE scope_id = ?1").await;
    let after = snapshot(&node, &scope).await;
    for table in ["scope", "memory", "promotion"] {
        assert_eq!(after.get(table), clean.get(table), "{table}");
    }
    let notices = "SELECT COUNT(*) AS count FROM outbox WHERE kind = 'memory'";
    assert_eq!(count(&node, notices).await, 0);
    let named = "SELECT COUNT(*) AS count FROM erasure_receipt
        WHERE instr(decision, 'ambergris-almanac') > 0
            OR (target = 'reconcile' AND instr(decision, 'quillfeather') > 0)";
    assert_eq!(count(&node, named).await, 0);

    // The run's own receipt names the scope by its id, also after another
    // erasure of it.
    capture(&node, &scope, &format!("{WORDS}, later")).await;
    assert_ne!(all().await.decision, erased.decision);
    assert_eq!(count(&node, named).await, 0);
    node.shutdown().await;
}
