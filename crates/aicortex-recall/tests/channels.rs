//! What each channel may see and what the trace says about it (spec 018 B-1,
//! B-2, B-9, B-10, B-11, D-7).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use aicortex_recall::{
    Channel, ChannelSet, ChannelTrace, Filter, Query, RecallConfig, RecallResult,
};
use aicortex_store::ScopeId;
use common::{Doc, NOW, add, add_entity, corpus, migrated, n_of, numbers, recall, scope};
use rahi_store::{Statement, StoreHandle, Value};

fn traced(result: &RecallResult, channel: Channel) -> &ChannelTrace {
    result
        .trace
        .per_channel
        .iter()
        .find(|traced| traced.channel == channel)
        .unwrap()
}

/// Write an active edge from `subject` to `object`, stated by `memory`.
async fn add_edge(store: &StoreHandle, scope: &ScopeId, id: &str, ends: [&str; 2], memory: u64) {
    let edge = Statement::with_params(
        "INSERT INTO edge (edge_id, scope_id, subject, predicate, object_entity, confidence,
                           extractor, extractor_version, valid_from, status, created)
         VALUES (?1, ?2, ?3, 'works_on', ?4, 900, 'fixture', 1, 1700000000, 'active', 1700000000)",
        vec![
            Value::from(id),
            Value::from(scope.as_str()),
            Value::from(ends[0]),
            Value::from(ends[1]),
        ],
    );
    let source = Statement::with_params(
        "INSERT INTO edge_source (scope_id, edge_id, memory_id) VALUES (?1, ?2, ?3)",
        vec![
            Value::from(scope.as_str()),
            Value::from(id),
            Value::from(common::memory_id(memory).to_string()),
        ],
    );
    store.txn(vec![edge, source]).await.unwrap();
}

/// B-11: a source's newest time and count are the caller's scope's alone, and
/// a source only another scope has is not reported.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b11_source_freshness_counts_the_callers_scope_only() {
    let node = migrated().await;
    let store = node.handle();
    let (alice, _) = scope("alice");
    let (bob, _) = scope("bob");
    add(&store, &alice, &Doc::new(1, "apple harvest", 9)).await;
    add(&store, &alice, &Doc::new(2, "apple cellar", 4)).await;
    for n in [11, 12, 13] {
        add(&store, &bob, &Doc::new(n, "apple harvest", 1)).await;
    }
    add(&store, &bob, &Doc::new(14, "apple post", 1).source("mail")).await;

    let mut query = Query::new(alice, "apple", 5);
    let result = recall(&node).recall(&query).await.unwrap();
    let sources = &result.freshness().sources;
    assert_eq!(sources.len(), 1, "{sources:?}");
    assert_eq!(sources[0].system, "notes");
    assert_eq!(sources[0].count, 2);
    assert_eq!(sources[0].newest.get(), NOW - 4 * common::DAY);

    query.filter.sources = vec!["mail".to_owned()];
    let result = recall(&node).recall(&query).await.unwrap();
    assert!(result.freshness().sources.is_empty());
    node.shutdown().await;
}

/// B-1: the trust filter is a predicate in every channel.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b1_the_trust_filter_narrows_every_channel() {
    let node = migrated().await;
    let store = node.handle();
    let (alice, alice_id) = scope("alice");
    corpus(&store, &alice).await;
    let all: Vec<_> = (1..=5).map(common::memory_id).collect();
    add_entity(&store, &alice_id, "ent-apple", "apple", &all).await;
    store
        .execute(
            "UPDATE memory SET trust = 'evidence' WHERE id = ?1",
            vec![Value::from(common::memory_id(2).to_string())],
        )
        .await
        .unwrap();
    for (trust, expected) in [("evidence", vec![2]), ("assertion", vec![1, 3, 4, 5])] {
        let mut query = Query::new(alice.clone(), "apple", 10);
        query.explain = true;
        query.filter = Filter {
            trusts: vec![trust.to_owned()],
            ..Filter::default()
        };
        let result = recall(&node).recall(&query).await.unwrap();
        let mut found = numbers(&result);
        found.sort_unstable();
        assert_eq!(found, expected, "{trust}");
        for traced in &result.trace.per_channel {
            assert!(!traced.candidates.is_empty(), "{:?}", traced.channel);
            assert!(
                traced
                    .candidates
                    .iter()
                    .all(|c| expected.contains(&n_of(c.memory_id))),
                "{trust}: {:?}",
                traced.channel
            );
        }
    }
    node.shutdown().await;
}

/// B-9: truncated means that something was left out. With no budget at all,
/// recency still returns its whole bounded list and a graph read of the one
/// entity is whole too, so neither is marked. With two entities the second is
/// not read, and the graph channel and the result both say so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b9_a_channel_is_truncated_only_when_it_left_something_out() {
    let node = migrated().await;
    let store = node.handle();
    let (alice, alice_id) = scope("alice");
    corpus(&store, &alice).await;
    let ids = [common::memory_id(1), common::memory_id(3)];
    add_entity(&store, &alice_id, "ent-1", "Dana", &ids[..1]).await;
    add_entity(&store, &alice_id, "ent-2", "Robin", &ids[1..]).await;
    let run = async |text: &str, budget: std::time::Duration| {
        let mut query = Query::new(alice.clone(), text, 5);
        query.channels = ChannelSet::of([Channel::Recency, Channel::Graph]);
        query.budget = budget;
        query.explain = true;
        recall(&node).recall(&query).await.unwrap()
    };
    let none = std::time::Duration::ZERO;

    let whole = run("Dana", none).await;
    let recent = traced(&whole, Channel::Recency);
    assert_eq!(recent.count, 3, "memories 2, 3 and 4 are inside the window");
    assert!(!recent.truncated && !traced(&whole, Channel::Graph).truncated);
    assert!(!whole.truncated());

    let cut = run("Dana and Robin", none).await;
    let graph = traced(&cut, Channel::Graph);
    assert_eq!(graph.count, 1);
    assert!(graph.truncated && cut.truncated());
    assert!(!traced(&cut, Channel::Recency).truncated);

    let ample = run("Dana and Robin", std::time::Duration::from_secs(60)).await;
    assert_eq!(traced(&ample, Channel::Graph).count, 2);
    assert!(!ample.truncated());
    node.shutdown().await;
}

/// B-2, D-7: a memory that mentions the entity scores 1, one reached over `n`
/// edges scores `1 / (1 + n)`, and the shorter of two ways counts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b2_the_graph_channel_scores_by_the_shortest_path() {
    let node = migrated().await;
    let store = node.handle();
    let (alice, alice_id) = scope("alice");
    corpus(&store, &alice).await;
    add_entity(&store, &alice_id, "ent-1", "Dana", &[common::memory_id(1)]).await;
    add_entity(&store, &alice_id, "ent-2", "Apollo", &[]).await;
    add_entity(&store, &alice_id, "ent-3", "Borealis", &[]).await;
    add_edge(&store, &alice_id, "edge-1", ["ent-1", "ent-2"], 2).await;
    add_edge(&store, &alice_id, "edge-2", ["ent-2", "ent-3"], 3).await;
    // Memory 1 also states an edge: it stays at path length zero.
    add_edge(&store, &alice_id, "edge-3", ["ent-1", "ent-3"], 1).await;

    let hops = async |text: &str| {
        let mut query = Query::new(alice.clone(), text, 5);
        query.channels = ChannelSet::of([Channel::Graph]);
        query.explain = true;
        let result = recall(&node).recall(&query).await.unwrap();
        let graph = traced(&result, Channel::Graph);
        let mut seen: Vec<_> = graph
            .candidates
            .iter()
            .map(|c| (n_of(c.memory_id), c.hops, c.score.to_string()))
            .collect();
        seen.sort_unstable();
        seen
    };
    let expected = |n, hops, score: &str| (n, Some(hops), score.to_owned());
    assert_eq!(
        hops("Dana").await,
        vec![
            expected(1, 0, "1"),
            expected(2, 1, "0.5"),
            expected(3, 2, (1.0_f64 / 3.0).to_string().as_str()),
        ]
    );
    // From Dana memory 3 is two edges away, from Apollo one.
    assert_eq!(
        hops("Dana and Apollo").await[2],
        expected(3, 1, "0.5"),
        "the shorter way counts"
    );
    node.shutdown().await;
}

/// B-2: a query is compared with its own model's vectors only. When the active
/// model is not the provider's, by name or by width, the vector channel is
/// skipped with a reason and the others still answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b2_the_vector_channel_is_skipped_under_another_model() {
    let node = migrated().await;
    let store = node.handle();
    let (alice, _) = scope("alice");
    corpus(&store, &alice).await;
    let query = Query::new(alice, "apple", 5);
    let vector = async || {
        let result = recall(&node).recall(&query).await.unwrap();
        assert!(traced(&result, Channel::Text).count > 0);
        let vector = traced(&result, Channel::Vector);
        (vector.count, vector.skipped.clone())
    };
    let (count, skipped) = vector().await;
    assert!(count > 0 && skipped.is_none());
    for change in ["model_id = 'another-model'", "dims = 3"] {
        let set = format!("UPDATE embedding_model SET {change}");
        store.execute(set, vec![]).await.unwrap();
        let (count, skipped) = vector().await;
        assert_eq!(count, 0, "{change}");
        assert_eq!(
            skipped.as_deref(),
            Some("the provider is not the active model"),
            "{change}"
        );
        store
            .execute(
                "UPDATE embedding_model SET model_id = ?1, dims = 2",
                vec![Value::from(common::MODEL)],
            )
            .await
            .unwrap();
    }
    node.shutdown().await;
}

/// B-10, D-7: the defaults are the recorded ones. A change to one needs an
/// evaluation run, so it must also change this test.
#[test]
fn b10_the_defaults_are_the_recorded_ones() {
    let config = RecallConfig::default();
    let weights = [
        Channel::Vector,
        Channel::Text,
        Channel::Graph,
        Channel::Recency,
    ]
    .map(|channel| config.weights.of(channel).to_string());
    assert_eq!(weights, ["1", "0.8", "0.6", "0.2"]);
    assert_eq!(config.rank_constant, 60);
    assert_eq!(config.overfetch, 4);
    assert_eq!(config.recency_half_life_secs, 7 * common::DAY);
    assert_eq!(config.importance_span.to_string(), "0.5");
    assert_eq!(config.freshness_limit, 16);
}
