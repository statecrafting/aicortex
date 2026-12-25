//! Typed edges, versioned re-extraction, the bounded walk, and contradiction
//! (spec 017 B-4, B-6, B-7, B-9, B-10; FR-003, FR-004, FR-005).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use aicortex_graph::{
    EdgeRun, EdgeStatus, EntityId, EntityRef, Extraction, ExtractionConfig, Extractor, HopEnd,
    KnownEntity, PlannedEdge, Predicate, WalkOptions, contradictions, derived_id, edges_of,
    neighbors, plan_edges,
};
use common::Versioned;
use rahi_types::{Error, UnixSeconds};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr003_re_extraction_supersedes_the_prior_version_and_keeps_the_count() {
    let node = common::migrated().await;
    let store = node.handle();
    let (scope, scope_id) = common::scope("alice");
    let m = common::add_memory(
        &store,
        &scope,
        "Dana Whitfield works on Apollo.",
        1_700_000_000,
    )
    .await;

    common::extract_with(
        &store,
        &scope_id,
        m,
        Versioned(1),
        ExtractionConfig::standard(),
    )
    .await;
    let active = |status: &'static str| {
        let store = store.clone();
        let scope_id = scope_id.clone();
        async move {
            common::count(
                &store,
                match status {
                    "active" => "SELECT COUNT(*) AS count FROM edge WHERE scope_id = ?1 AND status = 'active'",
                    _ => "SELECT COUNT(*) AS count FROM edge WHERE scope_id = ?1 AND status = 'superseded'",
                },
                vec![scope_id.as_str().into()],
            )
            .await
        }
    };
    assert_eq!(active("active").await, 1);
    assert_eq!(active("superseded").await, 0);

    let report = common::extract_with(
        &store,
        &scope_id,
        m,
        Versioned(2),
        ExtractionConfig::standard(),
    )
    .await;
    assert_eq!(report.completed, 1);
    assert_eq!(
        active("active").await,
        1,
        "the count of active edges is unchanged"
    );
    assert_eq!(
        active("superseded").await,
        1,
        "the version 1 edge was superseded, not duplicated"
    );

    let dana = common::entity_named(&store, &scope_id, "Dana Whitfield").await;
    let edges = edges_of(&store, &scope_id, &dana, Some(EdgeStatus::Active), 10)
        .await
        .unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].extractor_version, 2);
    assert_eq!(edges[0].extractor, "pattern");
    assert_eq!(edges[0].derived_from, vec![m]);
    assert_eq!(edges[0].predicate, Predicate::WorksOn);
    node.shutdown().await;
}

/// An extractor that finds nothing in any text.
#[derive(Clone, Copy, Debug)]
struct Blind(u32);

impl Extractor for Blind {
    fn name(&self) -> &str {
        "blind"
    }

    fn version(&self) -> u32 {
        self.0
    }

    fn extract(&self, _: &str, _: &[KnownEntity]) -> Result<Extraction, Error> {
        Ok(Extraction::default())
    }
}

/// B-7, D-16: a re-extraction that finds nothing keeps what an earlier version
/// found, and a later one that finds something replaces it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d16_an_empty_re_extraction_changes_nothing() {
    #[derive(Debug, PartialEq, serde::Deserialize)]
    struct Row {
        row: String,
    }
    let node = common::migrated().await;
    let store = node.handle();
    let (scope, scope_id) = common::scope("alice");
    let text = "Dana Whitfield works on Apollo.";
    let m = common::add_memory(&store, &scope, text, 1_700_000_000).await;
    let config = ExtractionConfig::standard;
    let graph = || async {
        let sql = "SELECT 'mention ' || entity_id || byte_start || extractor_version AS row
                FROM mention WHERE scope_id = ?1
             UNION ALL SELECT 'edge ' || e.edge_id || e.status || e.extractor_version || s.memory_id
                FROM edge e JOIN edge_source s ON s.scope_id = e.scope_id AND s.edge_id = e.edge_id
                WHERE e.scope_id = ?1
             UNION ALL SELECT 'entity ' || entity_id || canonical FROM entity WHERE scope_id = ?1
             ORDER BY row";
        let rows: Result<Vec<Row>, _> = store
            .query_consistent(sql, vec![scope_id.as_str().into()])
            .await;
        rows.unwrap()
    };
    common::extract_with(&store, &scope_id, m, Versioned(1), config()).await;
    let before = graph().await;
    assert_eq!(before.len(), 5, "{before:?}");

    let report = common::extract_with(&store, &scope_id, m, Blind(2), config()).await;
    assert_eq!(report.completed, 1);
    assert_eq!(graph().await, before);
    let again = common::extract_with(&store, &scope_id, m, Blind(2), config()).await;
    assert_eq!(again.claimed, 0, "the empty version is not run again");

    common::extract_with(&store, &scope_id, m, Versioned(3), config()).await;
    let dana = common::entity_named(&store, &scope_id, "Dana Whitfield").await;
    let edges = edges_of(&store, &scope_id, &dana, Some(EdgeStatus::Active), 10).await;
    let versions: Vec<_> = edges.unwrap().iter().map(|e| e.extractor_version).collect();
    assert_eq!(versions, [3]);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b7_extraction_is_idempotent_per_memory_and_version() {
    let node = common::migrated().await;
    let store = node.handle();
    let (scope, scope_id) = common::scope("alice");
    let m = common::add_memory(
        &store,
        &scope,
        "Dana Whitfield works on Apollo.",
        1_700_000_000,
    )
    .await;
    assert_eq!(common::extract(&store, &scope_id, m).await.completed, 1);
    let again = common::extract(&store, &scope_id, m).await;
    assert_eq!(again.claimed, 0, "the finished job is not claimed again");
    assert_eq!(
        common::count(
            &store,
            "SELECT COUNT(*) AS count FROM rahi_processing WHERE processor = 'extract.r1'",
            vec![],
        )
        .await,
        1
    );
    node.shutdown().await;
}

/// D-14: an id says nothing about what it names.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d14_ids_are_not_made_from_what_they_name() {
    let node = common::migrated().await;
    let store = node.handle();
    let (scope, scope_id) = common::scope("alice");
    let text = "Dana Whitfield works on Apollo.";
    let m = common::add_memory(&store, &scope, text, 1_700_000_000).await;
    common::extract(&store, &scope_id, m).await;
    let memory = m.to_string();
    let entity = async |name: &str, kind: &str| {
        let id = common::entity_named(&store, &scope_id, name).await;
        let (start, name) = (text.find(name).unwrap().to_string(), name.to_lowercase());
        let made = derived_id("ent", &[&scope_id, kind, &name, &memory, &start]);
        assert_ne!(id.as_str(), made, "{name}");
        id
    };
    let dana = entity("Dana Whitfield", "person").await;
    let apollo = entity("Apollo", "project").await;
    let edges = edges_of(&store, &scope_id, &dana, Some(EdgeStatus::Active), 10)
        .await
        .unwrap();
    let object = format!("e:{apollo}");
    let parts = [&scope_id, dana.as_str(), "works_on", &object, &memory, "1"];
    assert_eq!(edges.len(), 1);
    assert_ne!(edges[0].id.as_str(), derived_id("edg", &parts));
    node.shutdown().await;
}

/// B-7, D-14: what is planned says nothing about what is there when it commits.
/// Each plan here is made before any of them commits.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b7_plans_made_at_once_neither_double_an_edge_nor_revive_one() {
    let node = common::migrated().await;
    let store = node.handle();
    let (scope, scope_id) = common::scope("alice");
    let text = "Dana Whitfield works on Apollo.";
    let first = common::add_memory(&store, &scope, text, 1_700_000_000).await;
    let again = format!("Again: {text}");
    let second = common::add_memory(&store, &scope, &again, 1_700_000_001).await;
    let planned = [PlannedEdge {
        subject: EntityId::new("ent-dana".to_owned()),
        predicate: Predicate::WorksOn,
        object: EntityRef::Entity(EntityId::new("ent-apollo".to_owned())),
        confidence: 800,
    }];
    let plan = async |memory| {
        let run = EdgeRun {
            scope_id: &scope_id,
            memory,
            extractor: "pattern",
            version: 1,
            valid_from: UnixSeconds::new(1_700_000_000),
            now: UnixSeconds::new(1_700_000_100),
        };
        plan_edges(&store, &run, &planned).await.unwrap()
    };
    let counts = async || {
        let of = async |sql| common::count(&store, sql, vec![scope_id.as_str().into()]).await;
        [
            of("SELECT COUNT(*) AS count FROM edge WHERE scope_id = ?1").await,
            of("SELECT COUNT(*) AS count FROM edge WHERE scope_id = ?1 AND status = 'active'")
                .await,
            of("SELECT COUNT(*) AS count FROM edge_source WHERE scope_id = ?1").await,
        ]
    };
    let (one, same, other) = (plan(first).await, plan(first).await, plan(second).await);
    let late = (plan(first).await, plan(second).await);
    store.txn(one).await.unwrap();
    assert_eq!(counts().await, [1, 1, 1]);
    store.txn(same).await.unwrap();
    assert_eq!(counts().await, [1, 1, 1], "the same memory");
    store.txn(other).await.unwrap();
    assert_eq!(counts().await, [1, 1, 2], "another memory is a source");

    // Ended since, for example because a person decided against it.
    store
        .execute("UPDATE edge SET status = 'superseded'", vec![])
        .await
        .unwrap();
    store.txn(late.0).await.unwrap();
    store.txn(late.1).await.unwrap();
    for memory in [first, second] {
        store.txn(plan(memory).await).await.unwrap();
    }
    assert_eq!(counts().await, [1, 0, 2]);
    node.shutdown().await;
}

/// B-10, D-14: a plan that makes no edge records no contradiction either.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b10_a_plan_that_makes_no_edge_records_no_contradiction() {
    let node = common::migrated().await;
    let store = node.handle();
    let (scope, scope_id) = common::scope("alice");
    let mut memories = Vec::new();
    for text in ["One.", "Two.", "Three."] {
        memories.push(common::add_memory(&store, &scope, text, 1_700_000_000).await);
    }
    let plan = async |memory: usize, object: &str| {
        let run = EdgeRun {
            scope_id: &scope_id,
            memory: memories[memory],
            extractor: "pattern",
            version: 1,
            valid_from: UnixSeconds::new(1_700_000_000),
            now: UnixSeconds::new(1_700_000_100),
        };
        let planned = [PlannedEdge {
            subject: EntityId::new("ent-dana".to_owned()),
            predicate: Predicate::WorksOn,
            object: EntityRef::Entity(EntityId::new(object.to_owned())),
            confidence: 800,
        }];
        plan_edges(&store, &run, &planned).await.unwrap()
    };
    // Two that disagree, then the first again: for its memory and another.
    for (memory, object) in [(0, "ent-a"), (1, "ent-b"), (0, "ent-a"), (2, "ent-a")] {
        store.txn(plan(memory, object).await).await.unwrap();
    }
    let of = async |sql| common::count(&store, sql, vec![scope_id.as_str().into()]).await;
    let edges = of("SELECT COUNT(*) AS count FROM edge WHERE scope_id = ?1").await;
    let recorded = of("SELECT COUNT(*) AS count FROM contradiction WHERE scope_id = ?1").await;
    let whole = of("SELECT COUNT(*) AS count FROM contradiction c
         JOIN edge a ON a.edge_id = c.edge_a JOIN edge b ON b.edge_id = c.edge_b
         WHERE c.scope_id = ?1")
    .await;
    assert_eq!((edges, recorded, whole), (2, 1, 1));
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr004_a_bounded_walk_returns_memories_with_paths_and_ends_on_a_cycle() {
    let node = common::migrated().await;
    let store = node.handle();
    let (scope, scope_id) = common::scope("alice");
    let texts = [
        "Dana Whitfield works on Apollo.",
        "Apollo depends on Hermes.",
        "Hermes is part of Olympus.",
        "Hermes depends on Apollo.",
    ];
    let mut ids = Vec::new();
    for (n, text) in texts.iter().enumerate() {
        let m = common::add_memory(&store, &scope, text, 1_700_000_000 + n as u64).await;
        assert_eq!(common::extract(&store, &scope_id, m).await.completed, 1);
        ids.push(m);
    }
    let dana = common::entity_named(&store, &scope_id, "Dana Whitfield").await;
    let apollo = common::entity_named(&store, &scope_id, "Apollo").await;

    // Depth 2 from Dana: her own edge, then Apollo's two edges. The Olympus
    // edge is a third hop away.
    let hits = neighbors(&store, &scope_id, &dana, &WalkOptions::default())
        .await
        .unwrap();
    let reached: Vec<_> = hits.iter().map(|h| h.memory).collect();
    assert!(reached.contains(&ids[0]) && reached.contains(&ids[1]) && reached.contains(&ids[3]));
    assert!(
        !reached.contains(&ids[2]),
        "depth 2 stops before the third hop"
    );
    let first = hits.iter().find(|h| h.memory == ids[0]).unwrap();
    assert_eq!(first.path.0.len(), 1);
    assert_eq!(first.path.0[0].predicate, Predicate::WorksOn);
    assert_eq!(first.path.0[0].from, dana);
    assert_eq!(first.path.0[0].to, HopEnd::Entity(apollo.clone()));
    let second = hits.iter().find(|h| h.memory == ids[1]).unwrap();
    assert_eq!(
        second.path.0.len(),
        2,
        "the path is the route, not just the last edge"
    );

    // Deeper, on a graph with a cycle between Apollo and Hermes: it ends.
    let deep = neighbors(
        &store,
        &scope_id,
        &dana,
        &WalkOptions {
            depth: 4,
            ..WalkOptions::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(deep.len(), 4, "every memory once, despite the cycle");

    // A fan-out of one follows one edge per node per hop.
    let narrow = neighbors(
        &store,
        &scope_id,
        &apollo,
        &WalkOptions {
            depth: 1,
            fanout: 1,
            ..WalkOptions::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(narrow.len(), 1);
    let wide = neighbors(
        &store,
        &scope_id,
        &apollo,
        &WalkOptions {
            depth: 1,
            ..WalkOptions::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(wide.len(), 3);

    // A walk from another scope's id reaches nothing.
    let (_, other) = common::scope("bob");
    assert!(
        neighbors(&store, &other, &dana, &WalkOptions::default())
            .await
            .unwrap()
            .is_empty()
    );
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr005_two_contradicting_edges_make_one_record_and_neither_is_deleted() {
    let node = common::migrated().await;
    let store = node.handle();
    let (scope, scope_id) = common::scope("alice");
    let a = common::add_memory(
        &store,
        &scope,
        "Dana Whitfield works at Acme Corp.",
        1_700_000_000,
    )
    .await;
    let b = common::add_memory(
        &store,
        &scope,
        "Dana Whitfield works at Globex.",
        1_700_000_010,
    )
    .await;
    common::extract(&store, &scope_id, a).await;
    assert!(
        contradictions(&store, &scope_id, 10)
            .await
            .unwrap()
            .is_empty()
    );
    common::extract(&store, &scope_id, b).await;

    let found = contradictions(&store, &scope_id, 10).await.unwrap();
    assert_eq!(found.len(), 1, "exactly one contradiction record");
    assert_eq!(found[0].predicate, Predicate::WorksAt);
    assert_eq!(found[0].status, "open");
    assert_eq!(
        common::count(
            &store,
            "SELECT COUNT(*) AS count FROM edge WHERE scope_id = ?1 AND status = 'active'",
            vec![scope_id.as_str().into()],
        )
        .await,
        2,
        "neither edge was deleted or demoted"
    );

    // The same fact stated twice is one edge with two sources, not a clash.
    let c = common::add_memory(
        &store,
        &scope,
        "Dana Whitfield works at Acme Corp.",
        1_700_000_020,
    )
    .await;
    common::extract(&store, &scope_id, c).await;
    assert_eq!(
        contradictions(&store, &scope_id, 10).await.unwrap().len(),
        1
    );
    let dana = common::entity_named(&store, &scope_id, "Dana Whitfield").await;
    let edges = edges_of(&store, &scope_id, &dana, Some(EdgeStatus::Active), 10)
        .await
        .unwrap();
    assert_eq!(edges.len(), 2);
    assert!(edges.iter().any(|e| e.derived_from.len() == 2));
    node.shutdown().await;
}

/// A newer version that cannot read the text.
#[derive(Clone)]
struct Down;

impl Extractor for Down {
    fn name(&self) -> &str {
        "down"
    }

    fn version(&self) -> u32 {
        2
    }

    fn extract(&self, _text: &str, _known: &[KnownEntity]) -> Result<Extraction, Error> {
        Err(Error::Io("the extractor did not answer".to_owned()))
    }
}

/// D-15: when a newer version fails on a memory, what the older one found in it
/// stays, and the job is dead-lettered rather than recorded as done.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d15_a_failed_re_extraction_leaves_what_was_found_before() {
    let node = common::migrated().await;
    let store = node.handle();
    let (scope, scope_id) = common::scope("alice");
    let text = "Dana Whitfield works on Apollo.";
    let m = common::add_memory(&store, &scope, text, 1_700_000_000).await;
    let standard = ExtractionConfig::standard();
    common::extract_with(&store, &scope_id, m, Versioned(1), standard).await;
    let counts = async || {
        let mut found = Vec::new();
        for sql in [
            "SELECT COUNT(*) AS count FROM edge WHERE scope_id = ?1 AND status = 'active'
                AND extractor_version = 1",
            "SELECT COUNT(*) AS count FROM edge_source WHERE scope_id = ?1",
            "SELECT COUNT(*) AS count FROM mention WHERE scope_id = ?1
                AND extractor_version = 1",
            "SELECT COUNT(*) AS count FROM extraction WHERE scope_id = ?1",
        ] {
            found.push(common::count(&store, sql, vec![scope_id.as_str().into()]).await);
        }
        found
    };
    let before = counts().await;
    assert!(before.iter().all(|count| *count > 0), "{before:?}");

    let mut once = ExtractionConfig::standard();
    once.retry.max_attempts = 1;
    let report = common::extract_with(&store, &scope_id, m, Down, once).await;
    assert_eq!((report.claimed, report.completed, report.dead), (1, 0, 1));
    assert_eq!(counts().await, before);
    node.shutdown().await;
}
