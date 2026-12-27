//! The trace, persisted traces, and freshness signals (spec 018 B-5, B-6,
//! B-11; FR-007 to FR-009).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use aicortex_recall::{
    Channel, Delivery, DeliveryConfig, DeliveryRequest, Filter, Query, TraceStore,
};
use aicortex_store::recall_trace_table::remove_erased;
use common::{Doc, NOW, add, corpus, n_of, numbers, recall, scope, set_status};
use rahi_types::UnixSeconds;

const TOKEN: &str = "zanzibar-quokka-7731";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr007_a_persisted_trace_holds_no_memory_body() {
    let node = common::migrated().await;
    let store = node.handle();
    let (alice, alice_id) = scope("alice");
    corpus(&store, &alice).await;
    let marked = add(
        &store,
        &alice,
        &Doc::new(30, &format!("apple note carrying {TOKEN}"), 0),
    )
    .await;
    common::add_entity(
        &store,
        &alice_id,
        "ent-marked",
        "Zanzibar Quokka",
        &[marked],
    )
    .await;

    let result = recall(&node)
        .recall(&Query::new(alice, format!("apple {TOKEN}"), 5))
        .await
        .unwrap();
    assert!(
        numbers(&result).contains(&30),
        "the marked memory is recalled"
    );
    let persisted = result.trace.to_json().unwrap();
    assert!(!persisted.contains(TOKEN), "{persisted}");
    assert!(
        !persisted.contains("quokka"),
        "the query text is not stored"
    );
    assert!(!persisted.contains("Zanzibar"), "no entity name");
    assert!(persisted.contains(&result.trace.query_hash));
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_trace_is_always_computed_and_explain_only_trims_it() {
    let node = common::migrated().await;
    let store = node.handle();
    let (alice, _) = scope("alice");
    corpus(&store, &alice).await;
    let full = recall(&node)
        .recall(&Query::new(alice.clone(), "apple", 3))
        .await
        .unwrap();
    let mut brief_query = Query::new(alice, "apple", 3);
    brief_query.explain = false;
    let brief = recall(&node).recall(&brief_query).await.unwrap();

    assert_eq!(numbers(&full), numbers(&brief));
    assert_eq!(full.trace.query_hash, brief.trace.query_hash);
    for (a, b) in full.trace.per_channel.iter().zip(&brief.trace.per_channel) {
        assert_eq!(a.count, b.count, "{:?}", a.channel);
        assert!(!a.candidates.is_empty() || a.count == 0);
        assert!(b.candidates.is_empty());
    }
    assert!(brief.trace.fused.iter().all(|e| e.contributions.is_empty()));
    assert!(brief.trace.fused.iter().all(|e| !e.reason.is_empty()));
    assert!(full.trace.fused.iter().all(|e| !e.contributions.is_empty()));
    // The winning chunk's range travels with the result (B-4).
    let first = &full.memories[0];
    assert!(first.chunk.is_some_and(|range| range.end > range.start));
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn filters_are_predicates_in_every_channel() {
    let node = common::migrated().await;
    let store = node.handle();
    let (alice, _) = scope("alice");
    corpus(&store, &alice).await;
    let mut query = Query::new(alice, "apple boat", 10);
    query.filter = Filter {
        sources: vec!["mail".to_owned()],
        ..Filter::default()
    };
    let result = recall(&node).recall(&query).await.unwrap();
    // Only memory 5 came from `mail`; every channel agrees.
    for traced in &result.trace.per_channel {
        assert!(
            traced.candidates.iter().all(|c| n_of(c.memory_id) == 5),
            "{:?}",
            traced.channel
        );
    }
    assert_eq!(numbers(&result), vec![5]);

    let mut bad = Query::new(scope("alice").0, "apple", 3);
    bad.filter.trusts = vec!["root".to_owned()];
    assert!(recall(&node).recall(&bad).await.is_err());
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr008_freshness_sees_past_the_top_k_and_follows_erasure() {
    let node = common::migrated().await;
    let store = node.handle();
    let (alice, alice_id) = scope("alice");
    // Dana is mentioned by three memories: one old and strongly relevant, two
    // newer that the query's own words do not match.
    let relevant = add(&store, &alice, &Doc::new(1, "apple harvest notes", 9)).await;
    let newer = add(&store, &alice, &Doc::new(2, "unrelated filing", 3)).await;
    let newest = add(&store, &alice, &Doc::new(3, "another filing", 1)).await;
    let other = add(&store, &alice, &Doc::new(4, "boat apple orchard", 0)).await;
    common::add_entity(
        &store,
        &alice_id,
        "ent-dana",
        "Dana Whitfield",
        &[relevant, newer, newest],
    )
    .await;
    common::add_entity(&store, &alice_id, "ent-orchard", "orchard", &[other]).await;

    let mut query = Query::new(alice.clone(), "what is new with Dana Whitfield apple", 1);
    query.channels = aicortex_recall::ChannelSet::of([Channel::Text, Channel::Vector]);
    let result = recall(&node).recall(&query).await.unwrap();
    assert_eq!(result.memories.len(), 1);
    let entities = &result.freshness().entities;
    assert_eq!(entities.len(), 1, "{entities:?}");
    assert_eq!(entities[0].entity_id, "ent-dana");
    assert_eq!(entities[0].newest.get(), NOW - common::DAY);
    assert_eq!(entities[0].count, 3);
    assert!(!entities.iter().any(|e| e.entity_id == "ent-orchard"));

    set_status(&store, &alice_id, newest, "erased").await;
    let after = recall(&node).recall(&query).await.unwrap();
    let entities = &after.freshness().entities;
    assert_eq!(entities[0].newest.get(), NOW - 3 * common::DAY);
    assert_eq!(entities[0].count, 2);

    let sources = &after.freshness().sources;
    assert!(sources.iter().any(|s| s.system == "notes" && s.count == 3));
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr009_freshness_holds_no_body_name_or_alias_and_is_repeatable() {
    let node = common::migrated().await;
    let store = node.handle();
    let (alice, alice_id) = scope("alice");
    let marked = add(
        &store,
        &alice,
        &Doc::new(1, &format!("apple note carrying {TOKEN}"), 2),
    )
    .await;
    common::add_entity(&store, &alice_id, "ent-q", "Quokka Marshall", &[marked]).await;
    let mut query = Query::new(alice, format!("apple Quokka Marshall {TOKEN}"), 5);
    query.filter.sources = vec!["notes".to_owned(), "mail".to_owned()];
    let first = recall(&node).recall(&query).await.unwrap();
    let second = recall(&node).recall(&query).await.unwrap();

    let block = serde_json::to_string(first.freshness()).unwrap();
    assert!(!first.freshness().entities.is_empty());
    assert!(!first.freshness().sources.is_empty());
    for needle in [TOKEN, "Quokka", "quokka", "Marshall", "apple note"] {
        assert!(!block.contains(needle), "{needle} in {block}");
    }
    assert_eq!(block, serde_json::to_string(second.freshness()).unwrap());
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_filter_field_narrows_every_channel() {
    let node = common::migrated().await;
    let store = node.handle();
    let (alice, alice_id) = scope("alice");
    corpus(&store, &alice).await;
    common::add_entity(
        &store,
        &alice_id,
        "ent-orchard",
        "orchard",
        &[common::memory_id(2)],
    )
    .await;
    let run = |filter: Filter| {
        let alice = alice.clone();
        let node = &node;
        async move {
            let mut query = Query::new(alice, "apple orchard boat", 10);
            query.filter = filter;
            let result = recall(node).recall(&query).await.unwrap();
            numbers(&result)
        }
    };
    let day = |days: u64| Some(rahi_types::UnixSeconds::new(NOW - days * common::DAY));
    let from = run(Filter {
        created_from: day(5),
        ..Filter::default()
    })
    .await;
    assert!(from.iter().all(|n| [2, 3, 4].contains(n)), "{from:?}");
    let to = run(Filter {
        created_to: day(10),
        ..Filter::default()
    })
    .await;
    assert!(to.iter().all(|n| [1, 5].contains(n)), "{to:?}");
    let entity = run(Filter {
        entities: vec!["ent-orchard".to_owned()],
        ..Filter::default()
    })
    .await;
    assert_eq!(entity, vec![2]);
    let human = run(Filter {
        actor_kinds: vec!["human".to_owned()],
        trusts: vec!["assertion".to_owned()],
        kinds: vec!["observation".to_owned()],
        ..Filter::default()
    })
    .await;
    assert_eq!(human.len(), 5);
    let agent = run(Filter {
        actor_kinds: vec!["agent".to_owned()],
        ..Filter::default()
    })
    .await;
    assert!(agent.is_empty(), "{agent:?}");
    node.shutdown().await;
}

/// 034 D-31: a curator's digest is a list of ids and answers no question, so
/// no channel finds one unless references are asked for. Any other reference
/// is found as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d31_a_digest_is_found_only_when_references_are_asked_for() {
    let node = common::migrated().await;
    let store = node.handle();
    let (alice, alice_id) = scope("alice");
    for n in [1, 2] {
        let mut doc = Doc::new(n, "apple orchard", 1);
        doc.kind = aicortex_types::MemoryKind::Reference;
        add(&store, &alice, &doc).await;
    }
    let both = [common::memory_id(1), common::memory_id(2)];
    common::add_entity(&store, &alice_id, "ent-orchard", "orchard", &both).await;
    let digest = "UPDATE memory SET record = json_set(record, '$.provenance.extractor',
            json('{\"name\":\"curate.digest\",\"version\":\"1\"}')) WHERE id = ?1";
    let params = vec![rahi_store::Value::from(both[1].to_string())];
    store.execute(digest, params).await.unwrap();

    let mut query = Query::new(alice, "apple orchard", 10);
    let found = recall(&node).recall(&query).await.unwrap();
    assert_eq!(numbers(&found), vec![1]);
    query.filter.kinds = vec!["reference".to_owned()];
    let mut found = numbers(&recall(&node).recall(&query).await.unwrap());
    found.sort_unstable();
    assert_eq!(found, vec![1, 2]);
    node.shutdown().await;
}

/// 018 B-6: a trace is stored against its scope, keyed by its query hash, read
/// back inside its retention window and not after it, and never holds a body.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b6_a_stored_trace_reads_back_inside_its_window_and_scope_only() {
    let node = common::migrated().await;
    let store = node.handle();
    let (alice, alice_id) = scope("alice");
    let (_, bob_id) = scope("bob");
    corpus(&store, &alice).await;
    let marked = add(
        &store,
        &alice,
        &Doc::new(30, &format!("apple note carrying {TOKEN}"), 0),
    )
    .await;
    let start = TraceStore::begin(&store, &alice_id).await.unwrap();
    let result = recall(&node)
        .recall(&Query::new(alice.clone(), format!("apple {TOKEN}"), 5))
        .await
        .unwrap();
    assert!(numbers(&result).contains(&n_of(marked)));
    let delivery = Delivery::new(store.clone(), DeliveryConfig::default())
        .deliver(
            &alice,
            &result,
            &DeliveryRequest::parse(Some("chunk"), None, None).unwrap(),
        )
        .await
        .unwrap()
        .expect("the request asked for delivery");

    let now = UnixSeconds::new(NOW);
    let id = TraceStore::record(
        &store,
        &alice_id,
        &start,
        &result.trace,
        Some(&delivery.report),
        now,
        100,
    )
    .await
    .unwrap()
    .expect("the scope is not erased");

    let hash = &result.trace.query_hash;
    let read = TraceStore::by_hash(&store, &alice_id, hash, now, 10)
        .await
        .unwrap();
    assert_eq!(read.len(), 1);
    assert_eq!(read[0].trace_id, id);
    assert_eq!(read[0].expires_at, NOW + 100);
    assert_eq!(
        read[0].trace,
        serde_json::from_str::<serde_json::Value>(&result.trace.to_json().unwrap()).unwrap()
    );
    let stored = serde_json::to_string(&read[0]).unwrap_or_default();
    assert!(!stored.contains(TOKEN), "no body in the stored trace");
    // 025 B-5: the stored delivery report names the counter it enforced.
    let counter = &read[0].delivery.as_ref().unwrap()["counter"];
    assert_eq!(counter["id"], "utf8-bytes-div3");
    assert_eq!(counter["version"], 1);

    let other_scope = TraceStore::by_hash(&store, &bob_id, hash, now, 10)
        .await
        .unwrap();
    assert!(other_scope.is_empty(), "another scope reads none");
    let expired = TraceStore::by_hash(&store, &alice_id, hash, UnixSeconds::new(NOW + 100), 10)
        .await
        .unwrap();
    assert!(expired.is_empty(), "the window is exclusive at its end");
    node.shutdown().await;
}

/// 018 B-6: recording a trace removes the scope's expired ones, and a window
/// of zero seconds is refused because nobody could read it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b6_recording_prunes_expired_traces_and_refuses_an_empty_window() {
    let node = common::migrated().await;
    let store = node.handle();
    let (alice, alice_id) = scope("alice");
    corpus(&store, &alice).await;
    let start = TraceStore::begin(&store, &alice_id).await.unwrap();
    let result = recall(&node)
        .recall(&Query::new(alice, "apple", 3))
        .await
        .unwrap();
    #[derive(serde::Deserialize)]
    struct Count {
        count: i64,
    }
    let count = || async {
        let rows: Vec<Count> = store
            .query(
                "SELECT COUNT(*) AS count FROM recall_trace WHERE scope_id = ?1".to_owned(),
                vec![rahi_store::Value::from(alice_id.as_str())],
            )
            .await
            .unwrap();
        rows[0].count
    };

    TraceStore::record(
        &store,
        &alice_id,
        &start,
        &result.trace,
        None,
        UnixSeconds::new(NOW),
        10,
    )
    .await
    .unwrap();
    assert_eq!(count().await, 1);
    TraceStore::record(
        &store,
        &alice_id,
        &start,
        &result.trace,
        None,
        UnixSeconds::new(NOW + 1_000),
        10,
    )
    .await
    .unwrap();
    assert_eq!(count().await, 1, "the expired trace was removed");

    let refused = TraceStore::record(
        &store,
        &alice_id,
        &start,
        &result.trace,
        None,
        UnixSeconds::new(NOW),
        0,
    )
    .await
    .unwrap_err();
    assert!(
        refused.message().contains("at least one second"),
        "{refused}"
    );
    node.shutdown().await;
}

/// 018 B-6: a trace names no erased memory. A read leaves the id out as soon as
/// the memory is erased, and the pass takes it out of the stored trace, with
/// everything else as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b6_a_trace_names_no_erased_memory() {
    let node = common::migrated().await;
    let store = node.handle();
    let (alice, alice_id) = scope("alice");
    corpus(&store, &alice).await;
    let start = TraceStore::begin(&store, &alice_id).await.unwrap();
    let result = recall(&node)
        .recall(&Query::new(alice.clone(), "apple", 5))
        .await
        .unwrap();
    let delivery = Delivery::new(store.clone(), DeliveryConfig::default())
        .deliver(
            &alice,
            &result,
            &DeliveryRequest::parse(Some("chunk"), None, None).unwrap(),
        )
        .await
        .unwrap()
        .expect("the request asked for delivery");
    let now = UnixSeconds::new(NOW);
    let record = || async {
        let report = Some(&delivery.report);
        TraceStore::record(&store, &alice_id, &start, &result.trace, report, now, 100)
            .await
            .unwrap()
            .expect("the scope is not erased")
    };
    let read = || async {
        TraceStore::by_hash(&store, &alice_id, &result.trace.query_hash, now, 10)
            .await
            .unwrap()
    };
    let stored = || async {
        let rows: Vec<Held> = store
            .query_consistent(
                "SELECT trace || delivery AS held, listed FROM recall_trace".to_owned(),
                vec![],
            )
            .await
            .unwrap();
        rows
    };
    // One as this build stores it, and one as an older binary did.
    record().await;
    let older = record().await;
    for sql in [
        "UPDATE recall_trace SET listed = 0 WHERE trace_id = ?1",
        "DELETE FROM recall_trace_memory WHERE trace_id = ?1",
    ] {
        let params = vec![rahi_store::Value::from(older.as_str())];
        store.execute(sql, params).await.unwrap();
    }
    let whole = read().await;
    let pass = remove_erased(&store).await.unwrap();
    assert_eq!((pass.listed, pass.cleared), (1, 0));
    assert_eq!(read().await, whole, "nothing is erased");

    let gone: Vec<String> = result.memories[..2]
        .iter()
        .map(|memory| memory.memory_id.to_string())
        .collect();
    let kept = result.memories[2].memory_id.to_string();
    for memory in &result.memories[..2] {
        set_status(&store, &alice_id, memory.memory_id, "erased").await;
    }
    // Recorded after the erasure.
    record().await;
    let before = read().await;
    assert_eq!(before.len(), 3);
    for trace in &before {
        let text = serde_json::to_string(trace).unwrap();
        assert!(!gone.iter().any(|id| text.contains(id)), "{text}");
        assert!(text.contains(&kept));
        let fused = trace.trace["fused"].as_array().unwrap();
        assert_eq!(fused.len(), result.trace.fused.len(), "its place stays");
        assert_eq!(fused[0]["memory_id"], "erased");
        assert_eq!(fused[0]["score"], result.trace.fused[0].score);
        let priors = trace.trace["priors"].as_object().unwrap();
        assert_eq!(priors.len(), result.trace.priors.len() - 2);
        let results = trace.delivery.as_ref().unwrap()["results"].clone();
        assert_eq!(results[0]["memory_id"], "erased");
    }
    let raw = stored().await;
    assert!(raw.iter().all(|row| row.held.contains(&gone[0])));

    let pass = remove_erased(&store).await.unwrap();
    assert_eq!((pass.listed, pass.cleared), (0, 3));
    for row in stored().await {
        assert!(!gone.iter().any(|id| row.held.contains(id)), "{}", row.held);
        assert!(row.held.contains(&kept) && row.listed == 1);
    }
    assert_eq!(read().await, before, "a read answers what it answered");
    let again = remove_erased(&store).await.unwrap();
    assert_eq!((again.listed, again.cleared), (0, 0));

    // The list goes with its trace.
    let sql = "DELETE FROM recall_trace";
    store.execute(sql, vec![]).await.unwrap();
    let left = store
        .query_consistent::<Held>(
            "SELECT trace_id AS held, 0 AS listed FROM recall_trace_memory".to_owned(),
            vec![],
        )
        .await
        .unwrap();
    assert!(left.is_empty());
    node.shutdown().await;
}

/// 018 B-6: no trace is stored for an erased scope.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b6_no_trace_is_stored_for_an_erased_scope() {
    let node = common::migrated().await;
    let store = node.handle();
    let (alice, alice_id) = scope("alice");
    corpus(&store, &alice).await;
    let result = recall(&node)
        .recall(&Query::new(alice, "apple", 3))
        .await
        .unwrap();
    let now = UnixSeconds::new(NOW);
    let begin = || async { TraceStore::begin(&store, &alice_id).await.unwrap() };
    let record = |start| {
        let (store, alice_id, trace) = (&store, &alice_id, &result.trace);
        async move {
            TraceStore::record(store, alice_id, &start, trace, None, now, 100)
                .await
                .unwrap()
        }
    };
    // What a scope erasure leaves of the scope (014 D-24).
    let erase = |decision: &'static str, ready: i64| {
        let (store, id) = (&store, rahi_store::Value::from(alice_id.as_str()));
        async move {
            let sql = "INSERT OR REPLACE INTO erasure_receipt
                (scope_id, target, decision_id, decision, ready) VALUES (?1, '', ?2, '{}', ?3)";
            let with = vec![id.clone(), decision.into(), ready.into()];
            store.execute(sql, with).await.unwrap();
            if ready == 1 {
                let sql = "UPDATE scope SET owner = '' WHERE scope_id = ?1";
                store.execute(sql, vec![id]).await.unwrap();
            }
        }
    };
    let before = begin().await;
    assert!(record(before.clone()).await.is_some());
    erase("first", 0).await;
    let during = begin().await;
    erase("first", 1).await;
    for start in [before.clone(), during.clone(), begin().await] {
        assert!(record(start).await.is_none(), "the scope is erased");
    }
    // The first write after it brings the name back.
    let named = "UPDATE scope SET owner = 'alice'";
    store.execute(named, vec![]).await.unwrap();
    for start in [before, during] {
        assert!(record(start).await.is_none(), "the scope was erased");
    }
    let after = begin().await;
    assert!(record(after.clone()).await.is_some());
    erase("second", 1).await;
    store.execute(named, vec![]).await.unwrap();
    assert!(record(after).await.is_none(), "a later erasure");
    node.shutdown().await;
}

#[derive(serde::Deserialize)]
struct Held {
    held: String,
    listed: i64,
}
