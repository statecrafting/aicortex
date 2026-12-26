//! The conditions the graph's rules turn on, each shown from both sides (spec
//! 017 B-1, B-2, B-7, B-8, B-9, B-10, FR-006; D-4, D-7).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use std::sync::{Arc, Barrier, Mutex};

use aicortex_graph::walk::{MAX_DEPTH, MAX_FANOUT};
use aicortex_graph::{
    EdgeRun, EdgeStatus, EntityId, EntityKind, EntityRef, Extraction, ExtractionConfig,
    ExtractionWorker, Extractor, KnownEntity, MentionRef, PatternExtractor, PlannedEdge, Predicate,
    Resolution, Via, WalkOptions, contradictions, edges_of, merge, neighbors, plan_edges,
    read_scope, resolve, stage_merge, unmerge,
};
use aicortex_types::MemoryId;
use common::Versioned;
use rahi_store::{StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, UnixSeconds};

/// An extractor that fails once and then reads as the default one does. It
/// keeps the names it was told the scope knows.
#[derive(Clone, Default)]
struct FailsOnce {
    failed: Arc<Mutex<bool>>,
    known: Arc<Mutex<Vec<String>>>,
}

impl Extractor for FailsOnce {
    fn name(&self) -> &str {
        PatternExtractor::NAME
    }

    fn version(&self) -> u32 {
        PatternExtractor::VERSION
    }

    fn extract(&self, text: &str, known: &[KnownEntity]) -> Result<Extraction, Error> {
        let names = known.iter().flat_map(|entity| entity.surfaces.clone());
        self.known.lock().unwrap().extend(names);
        if !std::mem::replace(&mut *self.failed.lock().unwrap(), true) {
            return Err(Error::Io("the extractor did not answer".to_owned()));
        }
        PatternExtractor.extract(text, known)
    }
}

/// B-7: one failure is not the end of a job. It waits, and is then done.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b7_a_job_that_fails_once_waits_and_is_then_done() {
    let node = common::migrated().await;
    let store = node.handle();
    let (scope, scope_id) = common::scope("alice");
    let text = "Dana Whitfield works on Apollo.";
    let m = common::add_memory(&store, &scope, text, 1_700_000_000).await;
    let extractor = FailsOnce::default();
    let standard = ExtractionConfig::standard();
    let report = common::extract_with(&store, &scope_id, m, extractor.clone(), standard).await;
    assert_eq!((report.claimed, report.failed, report.dead), (1, 1, 0));
    let graph = read_scope(&store, &scope_id).await.unwrap();
    assert_eq!((graph.pending, graph.dead, graph.entities), (1, 0, 0));

    let worker = ExtractionWorker::new(extractor, standard, "graph-test-worker").unwrap();
    // The first drain was at this second, so the job still waits.
    let early = worker.drain(&store, UnixSeconds::new(1_700_000_100)).await;
    assert_eq!(early.unwrap().claimed, 0, "it is not retried at once");
    let later = worker.drain(&store, UnixSeconds::new(1_700_001_000)).await;
    assert_eq!(later.unwrap().completed, 1);
    let graph = read_scope(&store, &scope_id).await.unwrap();
    assert_eq!((graph.pending, graph.dead, graph.entities), (0, 0, 2));
    node.shutdown().await;
}

/// B-8: the worker tells the extractor the names the scope already knows.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b8_the_extractor_is_told_the_names_the_scope_knows() {
    let node = common::migrated().await;
    let store = node.handle();
    let (scope, scope_id) = common::scope("alice");
    let text = "Dana Whitfield works on Apollo.";
    let m = common::add_memory(&store, &scope, text, 1_700_000_000).await;
    common::extract(&store, &scope_id, m).await;
    let next = common::add_memory(&store, &scope, "Later.", 1_700_000_001).await;
    let extractor = FailsOnce::default();
    let standard = ExtractionConfig::standard();
    common::extract_with(&store, &scope_id, next, extractor.clone(), standard).await;
    let mut known = extractor.known.lock().unwrap().clone();
    known.sort_unstable();
    assert_eq!(known, ["Apollo", "Dana Whitfield"]);
    node.shutdown().await;
}

/// B-2, D-4: the last step needs a close context, the same kind, and a vector
/// of the same model, revision and normalization.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b2_a_vector_matches_only_when_close_and_of_the_same_kind_and_model() {
    let node = common::migrated().await;
    let store = node.handle();
    let (scope, scope_id) = common::scope("alice");
    let text = "Dana Whitfield works on Apollo.";
    let m = common::add_memory(&store, &scope, text, 1_700_000_000).await;
    common::embed(&store, &scope_id, m, text.len(), [1.0, 0.0]).await;
    common::extract(&store, &scope_id, m).await;
    let dana = common::entity_named(&store, &scope_id, "Dana Whitfield").await;
    let near = aicortex_graph::ContextVector {
        model_id: "graph-test".to_owned(),
        revision: 1,
        dims: 2,
        normalized: true,
        values: vec![0.93, 0.3676],
    };
    let ask = async |kind, context: &aicortex_graph::ContextVector| {
        let mention = MentionRef {
            surface: "D. W.",
            kind,
            context: Some(context),
        };
        resolve(&store, &scope_id, &mention).await.unwrap()
    };
    let found = Resolution::Existing {
        entity: dana,
        via: Via::Embedding,
    };
    assert_eq!(ask(EntityKind::Person, &near).await, found);
    assert_eq!(ask(EntityKind::Place, &near).await, Resolution::New);

    let mut other = near.clone();
    other.values = vec![0.91, 0.4146];
    let far = ask(EntityKind::Person, &other).await;
    assert_eq!(far, Resolution::New, "just under the threshold");
    let mut other = near.clone();
    other.model_id = "another".to_owned();
    assert_eq!(ask(EntityKind::Person, &other).await, Resolution::New);
    let mut other = near.clone();
    other.revision = 2;
    assert_eq!(ask(EntityKind::Person, &other).await, Resolution::New);
    let mut other = near.clone();
    other.normalized = false;
    assert_eq!(ask(EntityKind::Person, &other).await, Resolution::New);
    node.shutdown().await;
}

/// B-7: a new version takes its memory off a fact that another memory also
/// states, and the fact stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b7_re_extraction_leaves_a_fact_another_memory_states() {
    let node = common::migrated().await;
    let store = node.handle();
    let (scope, scope_id) = common::scope("alice");
    let standard = ExtractionConfig::standard();
    let mut memories = Vec::new();
    for text in [
        "Dana Whitfield works on Apollo.",
        "Yes. Dana Whitfield works on Apollo.",
    ] {
        let m = common::add_memory(&store, &scope, text, 1_700_000_000).await;
        common::extract_with(&store, &scope_id, m, Versioned(1), standard).await;
        memories.push(m);
    }
    let dana = common::entity_named(&store, &scope_id, "Dana Whitfield").await;
    let active = async || {
        edges_of(&store, &scope_id, &dana, Some(EdgeStatus::Active), 10)
            .await
            .unwrap()
    };
    let before = active().await;
    assert_eq!((before.len(), before[0].derived_from.len()), (1, 2));

    // The new version finds the person and no longer the fact.
    let run = EdgeRun {
        scope_id: &scope_id,
        memory: memories[0],
        extractor: "pattern",
        version: 2,
        valid_from: UnixSeconds::new(1_700_000_000),
        now: UnixSeconds::new(1_700_000_200),
    };
    let statements = plan_edges(&store, &run, &[]).await.unwrap();
    store.txn(statements).await.unwrap();
    let after = active().await;
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].id, before[0].id);
    assert_eq!(after[0].derived_from, [memories[1]]);
    node.shutdown().await;
}

async fn fact(
    store: &StoreHandle,
    scope_id: &str,
    memory: MemoryId,
    (subject, predicate, object): (&str, Predicate, EntityRef),
) {
    let run = EdgeRun {
        scope_id,
        memory,
        extractor: "pattern",
        version: 1,
        valid_from: UnixSeconds::new(1_700_000_000),
        now: UnixSeconds::new(1_700_000_100),
    };
    let planned = [PlannedEdge {
        subject: EntityId::new(subject.to_owned()),
        predicate,
        object,
        confidence: 800,
    }];
    let statements = plan_edges(store, &run, &planned).await.unwrap();
    store.txn(statements).await.unwrap();
}

/// B-10: a contradiction needs one subject, one predicate, two objects, both
/// active, and a time both hold. An object can be a literal.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b10_a_contradiction_needs_every_one_of_its_conditions() {
    let node = common::migrated().await;
    let store = node.handle();
    let entity = |id: &str| EntityRef::Entity(EntityId::new(id.to_owned()));
    let literal = |text: &str| EntityRef::Literal(text.to_owned());
    let works = Predicate::WorksOn;
    let first = || ("ent-dana", works, entity("ent-a"));
    let prefers = Predicate::Prefers;
    let cases = [
        (
            "entities",
            first(),
            ("ent-dana", works, entity("ent-b")),
            "",
            1,
        ),
        (
            "literals",
            ("ent-dana", prefers, literal("tea")),
            ("ent-dana", prefers, literal("coffee")),
            "",
            1,
        ),
        (
            "subject",
            first(),
            ("ent-lee", works, entity("ent-b")),
            "",
            0,
        ),
        (
            "predicate",
            first(),
            ("ent-dana", Predicate::WorksAt, entity("ent-b")),
            "",
            0,
        ),
        (
            "ended",
            first(),
            ("ent-dana", works, entity("ent-b")),
            "UPDATE edge SET valid_until = valid_from WHERE scope_id = ?1",
            0,
        ),
        (
            "superseded",
            first(),
            ("ent-dana", works, entity("ent-b")),
            "UPDATE edge SET status = 'superseded' WHERE scope_id = ?1",
            0,
        ),
    ];
    for (name, one, two, between, expected) in cases {
        let (scope, scope_id) = common::scope(name);
        let a = common::add_memory(&store, &scope, "One.", 1_700_000_000).await;
        let b = common::add_memory(&store, &scope, "Two.", 1_700_000_000).await;
        fact(&store, &scope_id, a, one).await;
        if !between.is_empty() {
            let params = vec![Value::from(scope_id.as_str())];
            store.execute(between, params).await.unwrap();
        }
        fact(&store, &scope_id, b, two).await;
        let found = contradictions(&store, &scope_id, 10).await.unwrap();
        assert_eq!(found.len(), expected, "{name}");
    }
    node.shutdown().await;
}

/// B-10, D-20: a merged entity is the one that absorbed it, so two facts about
/// the two contradict each other, and one fact told of both does not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b10_a_contradiction_follows_a_merge_on_both_ends() {
    let node = common::migrated().await;
    let store = node.handle();
    let works = Predicate::WorksOn;
    // Dana works on Apollo and Lee on Hermes; then one pair is merged, and a
    // third memory adds a fact.
    let cases = [
        (
            "another object",
            "Dana Whitfield",
            "Lee Park",
            "Dana Whitfield",
            "Zephyr",
            2,
        ),
        (
            "the absorbed one's fact",
            "Dana Whitfield",
            "Lee Park",
            "Dana Whitfield",
            "Hermes",
            1,
        ),
        (
            "told of the absorbed id",
            "Dana Whitfield",
            "Lee Park",
            "Lee Park",
            "Zephyr",
            2,
        ),
        (
            "the absorbed object",
            "Hermes",
            "Apollo",
            "Lee Park",
            "Apollo",
            0,
        ),
        (
            "the same object",
            "Hermes",
            "Apollo",
            "Dana Whitfield",
            "Hermes",
            0,
        ),
        ("no merge", "", "", "Dana Whitfield", "Hermes", 1),
    ];
    for (name, survivor, absorbed, subject, object, expected) in cases {
        let (scope, scope_id) = common::scope(name);
        for text in [
            "Dana Whitfield works on Apollo.",
            "Lee Park works on Hermes.",
            "Kim Stone works on Zephyr.",
        ] {
            let memory = common::add_memory(&store, &scope, text, 1_700_000_000).await;
            common::extract(&store, &scope_id, memory).await;
        }
        // Read before the merge, after which a name gives the survivor.
        let id = async |name: &str| common::entity_named(&store, &scope_id, name).await;
        let (subject, object) = (id(subject).await, id(object).await);
        if !survivor.is_empty() {
            let now = UnixSeconds::new(1_700_001_000);
            let (survivor, absorbed) = (id(survivor).await, id(absorbed).await);
            merge(&store, &scope_id, &survivor, &absorbed, now)
                .await
                .unwrap();
        }
        let third = common::add_memory(&store, &scope, "Three.", 1_700_000_000).await;
        let told = (subject.as_str(), works, EntityRef::Entity(object));
        fact(&store, &scope_id, third, told).await;
        let found = contradictions(&store, &scope_id, 10).await.unwrap();
        assert_eq!(found.len(), expected, "{name}");
    }
    node.shutdown().await;
}

/// D-20, a known limit and not a wish: a merge adds no edge, so two facts that
/// come to disagree by it are not recorded until another fact arrives, and
/// reversing the merge withdraws nothing. A change here is a change of D-20.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d20_a_merge_itself_records_no_contradiction_and_a_reversal_withdraws_none() {
    let node = common::migrated().await;
    let store = node.handle();
    let (scope, scope_id) = common::scope("alice");
    for text in [
        "Dana Whitfield works on Apollo.",
        "Lee Park works on Hermes.",
    ] {
        let memory = common::add_memory(&store, &scope, text, 1_700_000_000).await;
        common::extract(&store, &scope_id, memory).await;
    }
    let dana = common::entity_named(&store, &scope_id, "Dana Whitfield").await;
    let lee = common::entity_named(&store, &scope_id, "Lee Park").await;
    let open = async || contradictions(&store, &scope_id, 10).await.unwrap().len();
    let now = UnixSeconds::new(1_700_001_000);
    let made = merge(&store, &scope_id, &dana, &lee, now).await.unwrap();
    assert_eq!(open().await, 0);

    let third = common::add_memory(&store, &scope, "Three.", 1_700_000_000).await;
    let told = EntityRef::Literal("Zephyr".to_owned());
    fact(
        &store,
        &scope_id,
        third,
        (dana.as_str(), Predicate::WorksOn, told),
    )
    .await;
    assert_eq!(open().await, 2);
    unmerge(&store, &scope_id, &made, now).await.unwrap();
    assert_eq!(open().await, 2);
    node.shutdown().await;
}

/// D-7: a walk follows a merge from either id, the survivor has the facts of
/// both, and an entity that absorbed another is not merged itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d7_reads_follow_a_merge_and_merges_do_not_chain() {
    let node = common::migrated().await;
    let store = node.handle();
    let (scope, scope_id) = common::scope("alice");
    let mut memories = Vec::new();
    for text in [
        "Dana Whitfield works on Apollo.",
        "Lee Park works on Hermes.",
        "Kim Stone works on Zephyr.",
    ] {
        let m = common::add_memory(&store, &scope, text, 1_700_000_000).await;
        common::extract(&store, &scope_id, m).await;
        memories.push(m);
    }
    let dana = common::entity_named(&store, &scope_id, "Dana Whitfield").await;
    let lee = common::entity_named(&store, &scope_id, "Lee Park").await;
    let kim = common::entity_named(&store, &scope_id, "Kim Stone").await;
    let reached = async |entity: &EntityId| {
        // One hop, so what is reached is what the entity itself has.
        let options = WalkOptions {
            depth: 1,
            ..WalkOptions::default()
        };
        let hits = neighbors(&store, &scope_id, entity, &options).await;
        let mut ids: Vec<_> = hits.unwrap().iter().map(|hit| hit.memory).collect();
        ids.sort_unstable();
        ids
    };
    assert_eq!(reached(&dana).await, memories[..1]);

    let now = UnixSeconds::new(1_700_001_000);
    merge(&store, &scope_id, &dana, &lee, now).await.unwrap();
    for id in [&dana, &lee] {
        assert_eq!(reached(id).await, memories[..2], "{id}");
    }
    for id in [&dana, &lee] {
        let facts = edges_of(&store, &scope_id, id, Some(EdgeStatus::Active), 10).await;
        assert_eq!(facts.unwrap().len(), 2, "{id}");
    }

    let chained = merge(&store, &scope_id, &kim, &dana, now).await;
    assert!(matches!(chained, Err(Error::Validation(_))), "{chained:?}");
    assert_eq!(
        common::entity_named(&store, &scope_id, "Lee Park").await,
        dana
    );
    node.shutdown().await;
}

/// D-7, D-21: two merges at once make no chain either. Whichever commits first,
/// the other is refused, because each would be right only without the other.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d7_two_merges_at_once_make_no_chain() {
    let node = common::migrated().await;
    let store = node.handle();
    let now = UnixSeconds::new(1_700_001_000);
    for round in 0..10 {
        let (scope, scope_id) = common::scope(&format!("alice-{round}"));
        let people = ["Dana Whitfield", "Lee Park", "Kim Stone"];
        let text = people
            .map(|name| format!("{name} works on Apollo."))
            .join(" ");
        let memory = common::add_memory(&store, &scope, &text, 1_700_000_000).await;
        common::extract(&store, &scope_id, memory).await;
        let id = async |name: &str| common::entity_named(&store, &scope_id, name).await;
        let (dana, lee, kim) = (
            id("Dana Whitfield").await,
            id("Lee Park").await,
            id("Kim Stone").await,
        );
        let (into_lee, into_kim) = tokio::join!(
            merge(&store, &scope_id, &lee, &dana, now),
            merge(&store, &scope_id, &kim, &lee, now)
        );
        assert_ne!(
            into_lee.is_ok(),
            into_kim.is_ok(),
            "{into_lee:?} {into_kim:?}"
        );
        let survivor = if into_lee.is_ok() { &lee } else { &kim };
        let gone = if into_lee.is_ok() {
            "Dana Whitfield"
        } else {
            "Lee Park"
        };
        assert_eq!(id(gone).await, *survivor);
    }
    node.shutdown().await;
}

/// D-7, D-21: the transaction of a merge decides by itself. Each of these was
/// right when it was read, and another merge has committed since.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d7_a_merge_that_was_read_too_early_is_refused() {
    let node = common::migrated().await;
    let store = node.handle();
    let now = UnixSeconds::new(1_700_001_000);
    let (scope, scope_id) = common::scope("alice");
    let names = ["Dana Whitfield", "Lee Park", "Kim Stone"];
    let text = names.map(|name| format!("{name} works on Apollo."));
    let memory = common::add_memory(&store, &scope, &text.join(" "), 1_700_000_000).await;
    common::extract(&store, &scope_id, memory).await;
    let id = async |name: &str| common::entity_named(&store, &scope_id, name).await;
    let (dana, lee, kim) = (id(names[0]).await, id(names[1]).await, id(names[2]).await);
    merge(&store, &scope_id, &kim, &lee, now).await.unwrap();

    for (survivor, absorbed, why) in [
        (&lee, &dana, "the survivor is merged"),
        (&dana, &lee, "the absorbed one is merged"),
        (&dana, &kim, "the absorbed one has absorbed another"),
    ] {
        let mut txn = TxnBuilder::new();
        stage_merge(&mut txn, &scope_id, survivor, absorbed, now);
        let refused = store.txn(txn.into_statements()).await;
        assert!(
            matches!(refused, Err(Error::Conflict(_))),
            "{why}: {refused:?}"
        );
        let now_at = [id(names[0]).await, id(names[1]).await, id(names[2]).await];
        assert_eq!(now_at, [dana.clone(), kim.clone(), kim.clone()], "{why}");
    }
    node.shutdown().await;
}

/// B-9: a walk that asks for more than the bounds gets the bounds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b9_a_walk_is_bounded_whatever_it_asks_for() {
    let node = common::migrated().await;
    let store = node.handle();
    let (scope, scope_id) = common::scope("alice");
    common::add_memory(&store, &scope, "Seed.", 1_700_000_000).await;
    let entity = async |id: &str| {
        store
            .execute(
                "INSERT INTO entity (entity_id, scope_id, kind, canonical, first_seen, last_seen)
                 VALUES (?2, ?1, 'project', ?2, 1, 1)",
                vec![Value::from(scope_id.as_str()), Value::from(id)],
            )
            .await
            .unwrap();
    };
    let ask = async |start: &str, depth, fanout| {
        let options = WalkOptions {
            depth,
            fanout,
            ..WalkOptions::default()
        };
        let start = EntityId::new(start.to_owned());
        neighbors(&store, &scope_id, &start, &options)
            .await
            .unwrap()
    };
    let part_of = |to: &str| EntityRef::Entity(EntityId::new(to.to_owned()));

    // A chain two hops longer than the bound, each hop from its own memory.
    let hops = usize::from(MAX_DEPTH) + 2;
    for n in 0..=hops {
        entity(&format!("chain-{n}")).await;
    }
    for n in 0..hops {
        let memory = common::add_memory(&store, &scope, &format!("Hop {n}."), 1).await;
        let (from, to) = (format!("chain-{n}"), format!("chain-{}", n + 1));
        let planned = (from.as_str(), Predicate::PartOf, part_of(&to));
        fact(&store, &scope_id, memory, planned).await;
    }
    let deep = ask("chain-0", u8::MAX, 2).await;
    assert_eq!(deep.len(), usize::from(MAX_DEPTH));
    assert_eq!(ask("chain-0", 0, 1).await.len(), 1, "never less than a hop");

    // A hub with two more edges than the bound, each from its own memory.
    entity("hub").await;
    let edges = usize::from(MAX_FANOUT) + 2;
    for n in 0..edges {
        let memory = common::add_memory(&store, &scope, &format!("Spoke {n}."), 1).await;
        let planned = (
            "hub",
            Predicate::Prefers,
            EntityRef::Literal(format!("{n}")),
        );
        fact(&store, &scope_id, memory, planned).await;
    }
    let wide = ask("hub", 1, u16::MAX).await;
    assert_eq!(wide.len(), usize::from(MAX_FANOUT));
    assert_eq!(ask("hub", 1, 0).await.len(), 1);
    node.shutdown().await;
}

/// B-1: an entity belongs to one scope, so one name in two scopes is two
/// entities, by its text and by its vector.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b1_one_name_in_two_scopes_is_two_entities() {
    let node = common::migrated().await;
    let store = node.handle();
    let mut found = Vec::new();
    for owner in ["alice", "bob"] {
        let (scope, scope_id) = common::scope(owner);
        let text = "Dana Whitfield works on Apollo.";
        let m = common::add_memory(&store, &scope, text, 1_700_000_000).await;
        common::embed(&store, &scope_id, m, text.len(), [1.0, 0.0]).await;
        assert_eq!(common::extract(&store, &scope_id, m).await.completed, 1);
        // Each mention names an entity of its own scope.
        let own = "SELECT COUNT(*) AS count FROM mention x JOIN entity e
             ON e.entity_id = x.entity_id AND e.scope_id = x.scope_id WHERE x.scope_id = ?1";
        let params = vec![Value::from(scope_id.as_str())];
        assert_eq!(common::count(&store, own, params).await, 2, "{owner}");
        found.push(common::entity_named(&store, &scope_id, "Dana Whitfield").await);

        // A name nobody gave yet, in a context as close as can be.
        let context = aicortex_graph::ContextVector {
            model_id: "graph-test".to_owned(),
            revision: 1,
            dims: 2,
            normalized: true,
            values: vec![1.0, 0.0],
        };
        let mention = MentionRef {
            surface: "D. W.",
            kind: EntityKind::Person,
            context: Some(&context),
        };
        let near = resolve(&store, &scope_id, &mention).await.unwrap();
        let entity = found.last().unwrap().clone();
        let via = Via::Embedding;
        assert_eq!(near, Resolution::Existing { entity, via }, "{owner}");
    }
    assert_ne!(found[0], found[1]);
    node.shutdown().await;
}

/// The default extractor, which says when it has the text and then waits.
#[derive(Clone)]
struct Waits {
    has_text: Arc<Barrier>,
    go_on: Arc<Barrier>,
}

impl Extractor for Waits {
    fn name(&self) -> &str {
        PatternExtractor::NAME
    }

    fn version(&self) -> u32 {
        PatternExtractor::VERSION
    }

    fn extract(&self, text: &str, known: &[KnownEntity]) -> Result<Extraction, Error> {
        self.has_text.wait();
        self.go_on.wait();
        PatternExtractor.extract(text, known)
    }
}

/// FR-006: a memory erased while its text is being read adds nothing to the
/// graph.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr006_a_memory_erased_during_its_extraction_adds_nothing() {
    let node = common::migrated().await;
    let store = node.handle();
    let (scope, scope_id) = common::scope("alice");
    let text = "Dana Whitfield works on Apollo.";
    let m = common::add_memory(&store, &scope, text, 1_700_000_000).await;
    let (has_text, go_on) = (Arc::new(Barrier::new(2)), Arc::new(Barrier::new(2)));
    let extractor = Waits {
        has_text: Arc::clone(&has_text),
        go_on: Arc::clone(&go_on),
    };
    let run = {
        let (store, scope_id) = (store.clone(), scope_id.clone());
        let standard = ExtractionConfig::standard();
        tokio::spawn(async move {
            common::extract_with(&store, &scope_id, m, extractor, standard).await
        })
    };
    let wait = |at: Arc<Barrier>| tokio::task::spawn_blocking(move || at.wait());
    wait(has_text).await.unwrap();
    let erased = "UPDATE memory SET status = 'erased' WHERE scope_id = ?1";
    let params = vec![Value::from(scope_id.as_str())];
    store.execute(erased, params).await.unwrap();
    wait(go_on).await.unwrap();
    assert_eq!(run.await.unwrap().claimed, 1);
    for sql in [
        "SELECT COUNT(*) AS count FROM entity WHERE scope_id = ?1",
        "SELECT COUNT(*) AS count FROM entity_alias WHERE scope_id = ?1",
        "SELECT COUNT(*) AS count FROM mention WHERE scope_id = ?1",
        "SELECT COUNT(*) AS count FROM edge WHERE scope_id = ?1",
    ] {
        let params = vec![Value::from(scope_id.as_str())];
        assert_eq!(common::count(&store, sql, params).await, 0, "{sql}");
    }
    node.shutdown().await;
}
