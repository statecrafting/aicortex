//! Erasure reaches what the graph derived (spec 017 FR-006, 014 B-7).
//!
//! Graph rows are written directly, as the extraction worker of
//! `aicortex-graph` would, so this crate proves its own half of the
//! obligation: the mentions of an erased memory go, its edges lose it as a
//! source, an edge with no source left is marked `origin_erased` and kept, and
//! a scope erasure removes the whole graph.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use aicortex_store::{Authority, Eraser, Erasure, Lifecycle, ScopeId};
use aicortex_types::{Memory, MemoryId, Scope};
use rahi_store::{Statement, TxnBuilder, Value};
use rahi_types::UnixSeconds;

async fn capture(node: &common::Node, memory: &Memory) -> MemoryId {
    let admitted = common::admit(memory);
    let work = common::work(memory);
    let mut txn = TxnBuilder::new();
    let captured = Lifecycle::new()
        .capture(&node.handle(), &mut txn, &admitted, &work)
        .await
        .expect("the capture stages");
    node.handle()
        .txn(txn.into_statements())
        .await
        .expect("the capture commits");
    captured.id()
}

async fn seed_graph(node: &common::Node, scope: &Scope, a: MemoryId, b: MemoryId, tag: &str) {
    let s = ScopeId::of(scope);
    let sql = |text: &str, params: Vec<Value>| Statement::with_params(text.to_owned(), params);
    let id = |text: &str| Value::from(text);
    let mut statements = vec![
        sql(
            "INSERT INTO entity (entity_id, scope_id, kind, canonical, first_seen, last_seen)
             VALUES (?2, ?1, 'person', 'Dana', 1, 1)",
            vec![Value::from(&s), Value::from(format!("ent{tag}"))],
        ),
        sql(
            "INSERT INTO entity_alias (scope_id, entity_id, alias, normalized)
             VALUES (?1, ?2, 'Dana', 'dana')",
            vec![Value::from(&s), Value::from(format!("ent{tag}"))],
        ),
    ];
    for (memory, start) in [(a, 0), (b, 0)] {
        statements.push(sql(
            "INSERT INTO mention
             (scope_id, memory_id, entity_id, byte_start, byte_end, confidence, extractor,
              extractor_version)
             VALUES (?1, ?2, ?4, ?3, ?3 + 4, 800, 'pattern', 1)",
            vec![
                Value::from(&s),
                Value::from(memory.to_string()),
                Value::Integer(start),
                Value::from(format!("ent{tag}")),
            ],
        ));
        statements.push(sql(
            "INSERT INTO extraction (scope_id, memory_id, extractor, extractor_version, at)
             VALUES (?1, ?2, 'pattern', 1, 1)",
            vec![Value::from(&s), Value::from(memory.to_string())],
        ));
    }
    // `shared` is supported by both memories, `solo` only by the first.
    for (edge, object) in [("shared", "Acme"), ("solo", "Globex")] {
        statements.push(sql(
            "INSERT INTO edge
             (edge_id, scope_id, subject, predicate, object_literal, confidence, extractor,
              extractor_version, valid_from, status, created)
             VALUES (?2, ?1, ?4, 'works_at', ?3, 800, 'pattern', 1, 1, 'active', 1)",
            vec![
                Value::from(&s),
                Value::from(format!("{edge}{tag}")),
                id(object),
                Value::from(format!("ent{tag}")),
            ],
        ));
    }
    for (edge, memory) in [("shared", a), ("shared", b), ("solo", a)] {
        statements.push(sql(
            "INSERT INTO edge_source (scope_id, edge_id, memory_id) VALUES (?1, ?2, ?3)",
            vec![
                Value::from(&s),
                Value::from(format!("{edge}{tag}")),
                Value::from(memory.to_string()),
            ],
        ));
    }
    node.handle()
        .txn(statements)
        .await
        .expect("the graph rows commit");
}

async fn status_of(node: &common::Node, scope: &Scope, edge: &str) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Row {
        status: String,
    }
    let rows: Vec<Row> = node
        .handle()
        .query_consistent(
            "SELECT status FROM edge WHERE scope_id = ?1 AND edge_id = ?2".to_owned(),
            vec![Value::from(&ScopeId::of(scope)), Value::from(edge)],
        )
        .await
        .expect("an edge reads");
    rows.into_iter().next().map(|r| r.status)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr006_erasing_a_memory_removes_its_mentions_and_marks_edges_that_lost_every_source() {
    let node = common::node().await;
    let alice = common::scope("alice");
    let first = capture(
        &node,
        &common::memory(&alice, "Dana works at Acme", 1_700_000_000),
    )
    .await;
    let second = capture(
        &node,
        &common::memory(&alice, "Dana works at Acme too", 1_700_000_001),
    )
    .await;
    seed_graph(&node, &alice, first, second, "").await;
    let s = Value::from(&ScopeId::of(&alice));

    // The positive control: the rows are there before the erasure.
    assert_eq!(
        common::count(&node, "SELECT COUNT(*) AS count FROM mention", vec![]).await,
        2
    );
    assert_eq!(
        status_of(&node, &alice, "solo").await.as_deref(),
        Some("active")
    );

    let authority = Authority::of(common::sub("alice")).because("subject_request");
    let erased = Eraser::new()
        .erase(
            &node.handle(),
            &node.ledger,
            &Erasure::new(&alice, first, &authority, UnixSeconds::new(1_700_100_000)),
        )
        .await
        .expect("the erasure runs");
    assert!(erased.removed_derivatives >= 4, "{erased:?}");

    let count = |sql: &'static str, extra: Vec<Value>| {
        let node = &node;
        let mut params = vec![s.clone()];
        params.extend(extra);
        async move { common::count(node, sql, params).await }
    };
    assert_eq!(
        count(
            "SELECT COUNT(*) AS count FROM mention WHERE scope_id = ?1 AND memory_id = ?2",
            vec![Value::from(first.to_string())]
        )
        .await,
        0,
        "its mentions are gone"
    );
    assert_eq!(
        count(
            "SELECT COUNT(*) AS count FROM mention WHERE scope_id = ?1",
            vec![]
        )
        .await,
        1,
        "the other memory's mention stands"
    );
    assert_eq!(
        count(
            "SELECT COUNT(*) AS count FROM extraction WHERE scope_id = ?1 AND memory_id = ?2",
            vec![Value::from(first.to_string())]
        )
        .await,
        0
    );
    assert_eq!(
        count(
            "SELECT COUNT(*) AS count FROM edge_source WHERE scope_id = ?1 AND edge_id = 'shared'",
            vec![]
        )
        .await,
        1,
        "derived_from is reduced by the erased memory"
    );
    assert_eq!(
        status_of(&node, &alice, "shared").await.as_deref(),
        Some("active")
    );
    assert_eq!(
        status_of(&node, &alice, "solo").await.as_deref(),
        Some("origin_erased"),
        "an edge whose last source was erased is marked, and kept"
    );
    let literals = "SELECT COUNT(*) AS count FROM edge WHERE scope_id = ?1 AND object_literal = ?2";
    assert_eq!(
        count(literals, vec![Value::from("Globex")]).await,
        0,
        "B-11"
    );
    assert_eq!(count(literals, vec![Value::from("Acme")]).await, 1, "B-11");

    // The second memory's erasure takes the last source of `shared` too.
    Eraser::new()
        .erase(
            &node.handle(),
            &node.ledger,
            &Erasure::new(&alice, second, &authority, UnixSeconds::new(1_700_100_001)),
        )
        .await
        .expect("the second erasure runs");
    assert_eq!(
        status_of(&node, &alice, "shared").await.as_deref(),
        Some("origin_erased")
    );
    assert_eq!(
        count(
            "SELECT COUNT(*) AS count FROM edge WHERE scope_id = ?1",
            vec![]
        )
        .await,
        2,
        "no edge row is deleted"
    );
    assert_eq!(count(literals, vec![Value::from("")]).await, 2, "B-11");
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr006_scope_erasure_removes_the_scopes_whole_graph_and_no_other() {
    let node = common::node().await;
    let alice = common::scope("alice");
    let bob = common::scope("bob");
    let a1 = capture(
        &node,
        &common::memory(&alice, "Dana works at Acme", 1_700_000_000),
    )
    .await;
    let a2 = capture(
        &node,
        &common::memory(&alice, "Dana works at Acme too", 1_700_000_001),
    )
    .await;
    let b1 = capture(
        &node,
        &common::memory(&bob, "Dana works at Acme", 1_700_000_002),
    )
    .await;
    let b2 = capture(
        &node,
        &common::memory(&bob, "Dana works at Acme too", 1_700_000_003),
    )
    .await;
    seed_graph(&node, &alice, a1, a2, "-a").await;
    seed_graph(&node, &bob, b1, b2, "-b").await;

    Eraser::new()
        .erase_scope(
            &node.handle(),
            &node.ledger,
            &alice,
            &Authority::of(common::sub("alice")).because("subject_request"),
            100,
            UnixSeconds::new(1_700_100_000),
        )
        .await
        .expect("the scope erasure runs");

    let alice_id = Value::from(&ScopeId::of(&alice));
    let bob_id = Value::from(&ScopeId::of(&bob));
    for table in [
        "entity",
        "entity_alias",
        "mention",
        "edge",
        "edge_source",
        "extraction",
    ] {
        let sql: &'static str = match table {
            "entity" => "SELECT COUNT(*) AS count FROM entity WHERE scope_id = ?1",
            "entity_alias" => "SELECT COUNT(*) AS count FROM entity_alias WHERE scope_id = ?1",
            "mention" => "SELECT COUNT(*) AS count FROM mention WHERE scope_id = ?1",
            "edge" => "SELECT COUNT(*) AS count FROM edge WHERE scope_id = ?1",
            "edge_source" => "SELECT COUNT(*) AS count FROM edge_source WHERE scope_id = ?1",
            _ => "SELECT COUNT(*) AS count FROM extraction WHERE scope_id = ?1",
        };
        assert_eq!(
            common::count(&node, sql, vec![alice_id.clone()]).await,
            0,
            "{table}"
        );
        assert!(
            common::count(&node, sql, vec![bob_id.clone()]).await > 0,
            "{table} of another scope is untouched"
        );
    }
    node.shutdown().await;
}

#[derive(Debug, serde::Deserialize)]
struct Named {
    canonical: String,
    aliases: String,
    vector: i64,
}

/// An entity's name, its aliases in byte order, and whether it has a vector.
async fn named(node: &common::Node, scope: &Scope, entity: &str) -> (String, String, bool) {
    let rows: Vec<Named> = node
        .handle()
        .query_consistent(
            "SELECT canonical, vector IS NOT NULL AS vector, COALESCE((
                SELECT group_concat(alias, '|') FROM (SELECT alias FROM entity_alias
                    WHERE scope_id = ?1 AND entity_id = ?2 ORDER BY alias)), '') AS aliases
             FROM entity WHERE scope_id = ?1 AND entity_id = ?2"
                .to_owned(),
            vec![Value::from(&ScopeId::of(scope)), Value::from(entity)],
        )
        .await
        .expect("an entity reads");
    let row = rows.into_iter().next().expect("the entity row stays");
    (row.canonical, row.aliases, row.vector != 0)
}

/// Write an entity with a vector and these aliases; the first is its name.
async fn entity(node: &common::Node, scope: &Scope, id: &str, aliases: &[&str]) {
    let scope_id = ScopeId::of(scope);
    let mut statements = vec![Statement::with_params(
        "INSERT INTO entity (entity_id, scope_id, kind, canonical, first_seen, last_seen,
            vector_model, vector_revision, vector_dims, vector_normalized, vector)
         VALUES (?2, ?1, 'person', ?3, 1, 1, 'test', 1, 1, 1, x'0000803f')",
        vec![
            Value::from(&scope_id),
            Value::from(id),
            Value::from(aliases[0]),
        ],
    )];
    for alias in aliases {
        statements.push(Statement::with_params(
            "INSERT INTO entity_alias (scope_id, entity_id, alias, normalized)
             VALUES (?1, ?2, ?3, lower(?3))",
            vec![Value::from(&scope_id), Value::from(id), Value::from(*alias)],
        ));
    }
    node.handle()
        .txn(statements)
        .await
        .expect("the entity commits");
}

/// Mention `entity` in `memory` wherever `text` says `surface` first.
async fn mention(
    node: &common::Node,
    scope: &Scope,
    memory: MemoryId,
    text: &str,
    entity: &str,
    surface: &str,
) {
    let start = text.find(surface).expect("the text says it");
    node.handle()
        .txn(vec![Statement::with_params(
            "INSERT INTO mention (scope_id, memory_id, entity_id, byte_start, byte_end,
                confidence, extractor, extractor_version)
             VALUES (?1, ?2, ?3, ?4, ?5, 800, 'pattern', 1)",
            vec![
                Value::from(&ScopeId::of(scope)),
                Value::from(memory.to_string()),
                Value::from(entity),
                Value::Integer(i64::try_from(start).unwrap()),
                Value::Integer(i64::try_from(start + surface.len()).unwrap()),
            ],
        )])
        .await
        .expect("the mention commits");
}

/// B-11, AC-3: a name goes with the last memory that states it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b11_a_name_goes_with_the_last_memory_that_states_it() {
    let node = common::node().await;
    let alice = common::scope("alice");
    // The accent makes a byte offset differ from a character offset.
    let texts = [
        "é: Dana Whitfield, called Zed, met Quinn and Gina",
        "é: Dana or D. Whitfield met bea and Gina",
        "é: Dana or Dee met Bea",
    ];
    let mut ids = Vec::new();
    for (text, at) in texts.iter().zip(1_700_000_000..) {
        ids.push(capture(&node, &common::memory(&alice, text, at)).await);
    }
    // Derived from the last one, and says the same names.
    let copy = "é: a summary of Dana or Dee";
    let derived = common::derived_memory(
        &alice,
        copy,
        1_700_000_010,
        aicortex_types::MemoryKind::Observation,
        vec![ids[2]],
    );
    let derived = capture(&node, &derived).await;

    let dana = ["Dana Whitfield", "Zed", "Dana", "D. Whitfield", "Dee"];
    entity(&node, &alice, "dana", &dana).await;
    entity(&node, &alice, "quinn", &["Quinn", "bea", "Bea"]).await;
    // Absorbed by `dana` and separated again: a later mention is on `dana`.
    entity(&node, &alice, "gina", &["Gina"]).await;
    entity(&node, &alice, "other", &["Zed"]).await;
    node.handle()
        .txn(vec![Statement::with_params(
            "INSERT INTO entity_merge (merge_id, scope_id, survivor, absorbed, merged_at,
                retain_until, reversed_at) VALUES ('m', ?1, 'dana', 'gina', 1, 9, 2)",
            vec![Value::from(&ScopeId::of(&alice))],
        )])
        .await
        .unwrap();
    for (at, entity, surface) in [
        (0, "dana", "Dana Whitfield"),
        (0, "dana", "Zed"),
        (0, "quinn", "Quinn"),
        (0, "gina", "Gina"),
        (1, "dana", "Dana"),
        (1, "dana", "D. Whitfield"),
        (1, "quinn", "bea"),
        (1, "dana", "Gina"),
        (2, "dana", "Dana"),
        (2, "dana", "Dee"),
        (2, "quinn", "Bea"),
    ] {
        mention(&node, &alice, ids[at], texts[at], entity, surface).await;
    }
    for surface in ["Dana", "Dee"] {
        mention(&node, &alice, derived, copy, "dana", surface).await;
    }

    let authority = Authority::of(common::sub("alice")).because("subject_request");
    let request = |at: usize| {
        let now = UnixSeconds::new(1_700_100_000 + at as u64);
        Erasure::new(&alice, ids[at], &authority, now)
    };
    let eraser = Eraser::new();
    let (store, ledger) = (node.handle(), &node.ledger);
    let state = |entity: &'static str| named(&node, &alice, entity);
    let is = |name: &str, aliases: &str, vector| (name.to_owned(), aliases.to_owned(), vector);

    eraser.erase(&store, ledger, &request(0)).await.unwrap();
    // The alias three memories state is the name now, not the first in order.
    assert_eq!(
        state("dana").await,
        is("Dana", "D. Whitfield|Dana|Dee", false)
    );
    // One memory each: the first in byte order.
    assert_eq!(state("quinn").await, is("Bea", "Bea|bea", false));
    // The second memory still says it, in a mention on the survivor.
    assert_eq!(state("gina").await, is("Gina", "Gina", false));
    // No mention, no part in this.
    assert_eq!(state("other").await, is("Zed", "Zed", true));

    eraser.erase(&store, ledger, &request(1)).await.unwrap();
    assert_eq!(state("dana").await, is("Dana", "Dana|Dee", false));
    assert_eq!(state("quinn").await, is("Bea", "Bea", false));
    assert_eq!(state("gina").await, is("", "", false));

    // What goes in one cascade does not vouch for each other.
    let last = request(2).cascading();
    let done = eraser.erase(&store, ledger, &last).await.unwrap();
    assert_eq!(done.cascaded, [derived]);
    assert_eq!(state("dana").await, is("", "", false));
    assert_eq!(state("quinn").await, is("", "", false));
    node.shutdown().await;
}

/// B-11: a wiki link states its target, and a name the erased memory does not
/// hold is left alone, whoever wrote it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b11_an_erasure_takes_no_name_that_is_not_its_own() {
    let node = common::node().await;
    // The link's entity is a concept, or has absorbed one.
    for (owner, setup) in [
        (
            "alice",
            "UPDATE entity SET kind = 'concept' WHERE scope_id = ?1 AND entity_id = 'alice-e'",
        ),
        (
            "bob",
            "INSERT INTO entity (entity_id, scope_id, kind, canonical, first_seen, last_seen)
             VALUES ('bob-c', ?1, 'concept', '', 1, 1)",
        ),
    ] {
        let scope = common::scope(owner);
        let link = "See [[Apollo|the plan]] first";
        let kept = capture(&node, &common::memory(&scope, link, 1_700_000_000)).await;
        let late = "Apollo is late";
        let gone = capture(&node, &common::memory(&scope, late, 1_700_000_001)).await;
        let id = format!("{owner}-e");
        entity(&node, &scope, &id, &["Apollo", "The Project"]).await;
        let own = || vec![Value::from(&ScopeId::of(&scope))];
        node.handle()
            .txn(vec![
                Statement::with_params(setup, own()),
                Statement::with_params(
                    "INSERT INTO entity_merge (merge_id, scope_id, survivor, absorbed,
                        merged_at, retain_until)
                     SELECT entity_id, ?1, 'bob-e', entity_id, 1, 9 FROM entity
                     WHERE scope_id = ?1 AND entity_id = 'bob-c'",
                    own(),
                ),
            ])
            .await
            .unwrap();
        mention(&node, &scope, kept, link, &id, "[[Apollo|the plan]]").await;
        mention(&node, &scope, gone, late, &id, "Apollo").await;
        let authority = Authority::of(common::sub(owner)).because("subject_request");
        for (memory, left) in [(gone, "Apollo|The Project"), (kept, "The Project")] {
            let now = UnixSeconds::new(1_700_100_000);
            Eraser::new()
                .erase(
                    &node.handle(),
                    &node.ledger,
                    &Erasure::new(&scope, memory, &authority, now),
                )
                .await
                .expect("the erasure runs");
            let (name, aliases, _) = named(&node, &scope, &id).await;
            assert_eq!(aliases, left, "{owner}");
            assert_eq!(name, left.split('|').next().unwrap(), "{owner}");
        }
    }
    node.shutdown().await;
}

/// B-11: a memory whose record does not read states nothing, and does not stop
/// the erasure of another.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b11_a_damaged_memory_does_not_stop_an_erasure() {
    let node = common::node().await;
    let alice = common::scope("alice");
    let text = "Dana met Dee";
    let kept = capture(&node, &common::memory(&alice, text, 1_700_000_000)).await;
    let gone = capture(&node, &common::memory(&alice, "Dana left", 1_700_000_001)).await;
    entity(&node, &alice, "dana", &["Dana"]).await;
    mention(&node, &alice, kept, text, "dana", "Dana").await;
    mention(&node, &alice, gone, "Dana left", "dana", "Dana").await;
    node.handle()
        .txn(vec![Statement::with_params(
            "UPDATE memory SET record = '{not json' WHERE id = ?1",
            vec![Value::from(kept.to_string())],
        )])
        .await
        .unwrap();
    let authority = Authority::of(common::sub("alice")).because("subject_request");
    let request = Erasure::new(&alice, gone, &authority, UnixSeconds::new(1_700_100_000));
    Eraser::new()
        .erase(&node.handle(), &node.ledger, &request)
        .await
        .expect("the erasure runs");
    let named = named(&node, &alice, "dana").await;
    assert_eq!(named, (String::new(), String::new(), false));
    node.shutdown().await;
}
