//! The repositories, checked (spec 012).
//!
//! - B-4, FR-002: a capture is one transaction, and a failure on its last
//!   statement leaves no trace of the first.
//! - B-3, B-9, FR-003: a read for scope A never returns a row of scope B,
//!   over a fixture with two scopes and identical content, including the
//!   derivation rows.
//! - B-7, FR-004: 5000 rows page exactly once each, with a concurrent insert
//!   landing mid-listing.
//! - B-7, FR-005: a cursor is bound to its scope and its filter, and a
//!   tampered one is refused.
//! - B-6, FR-006: `stats` is one statement whose plan touches only the
//!   counter table.
//! - B-8: a body over the ceiling is refused at the storage boundary.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use std::collections::HashSet;

use aicortex_store::provenance_repo::TurnRange;
use aicortex_store::{
    Counters, Cursor, CursorKey, EmbeddingTarget, MemoryFilter, MemoryRepo, ProvenanceRepo,
    ScopeId, ScopeRepo, StatusFilter,
};
use aicortex_types::{
    ConversationId, ConversationRef, ExtractorVersion, MemoryId, MemoryKind, SourceSystem,
};
use rahi_store::{Statement, TxnBuilder, Value};
use rahi_types::{Error, UnixSeconds};
use serde::Deserialize;

fn key() -> CursorKey {
    CursorKey::new([9u8; CursorKey::BYTES])
}

#[derive(Debug, Deserialize)]
struct Count {
    count: i64,
}

#[derive(Debug, Deserialize)]
struct Plan {
    detail: String,
}

/// How many rows a table holds, over every scope: a test-only read, which is
/// why it lives here and not in the crate (B-3 governs the crate's statements
/// and this one proves a row is absent everywhere).
async fn rows(store: &rahi_store::StoreHandle, table: &str) -> i64 {
    let counted: Vec<Count> = store
        .query_consistent(format!("SELECT count(*) AS count FROM {table}"), vec![])
        .await
        .unwrap();
    counted.first().map(|row| row.count).unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b4_fr002_a_capture_commits_whole_or_leaves_nothing() {
    let fixture = common::Fixture::migrated().await;
    let store = fixture.handle();
    let repo = MemoryRepo::new();
    let scope = common::scope("atomic");

    // Two parents, so the capture under test carries two derivation rows.
    let mut parents = Vec::new();
    for (position, text) in ["parent one", "parent two"].into_iter().enumerate() {
        let parent = common::memory(&scope, text, 1_000 + position as u64);
        let mut txn = TxnBuilder::new();
        repo.insert(
            &mut txn,
            &common::admit(&parent),
            &parent.provenance,
            &EmbeddingTarget::observe(&store).await.unwrap(),
            &common::work(&parent),
        )
        .unwrap();
        store.txn(txn.into_statements()).await.unwrap();
        parents.push(parent.id);
    }

    let mut derived = common::memory(&scope, "derived from both", 2_000);
    derived.provenance = derived.provenance.clone().derived(
        parents.clone(),
        ExtractorVersion::new("test-extractor", "1").unwrap(),
    );

    let before = (
        rows(&store, "memory").await,
        rows(&store, "provenance").await,
        rows(&store, "memory_derivation").await,
        rows(&store, "outbox").await,
        rows(&store, "rahi_processing").await,
    );

    // The whole capture, then one statement that cannot succeed. rahi's `txn`
    // is one Raft operation inside one SQLite transaction, so the failure
    // rolls back everything staged before it.
    let mut txn = TxnBuilder::new();
    repo.insert(
        &mut txn,
        &common::admit(&derived),
        &derived.provenance,
        &EmbeddingTarget::observe(&store).await.unwrap(),
        &common::work(&derived),
    )
    .unwrap();
    let staged = txn.len();
    assert_eq!(
        staged, 12,
        "a storage insert with two parents stages scope, memory, provenance, two derivations, the refusal and the mark for an erased parent (014 D-23, D-21), the source log row (014 B-2), counter, the embedding model guard and job (015 B-1), outbox"
    );
    txn.push(Statement::with_params(
        "INSERT INTO memory (id) VALUES ($1)",
        vec![Value::from("this row has no scope and cannot land")],
    ));
    let outcome = store.txn(txn.into_statements()).await;
    assert!(outcome.is_err(), "the failing statement was accepted");

    assert_eq!(
        (
            rows(&store, "memory").await,
            rows(&store, "provenance").await,
            rows(&store, "memory_derivation").await,
            rows(&store, "outbox").await,
            rows(&store, "rahi_processing").await,
        ),
        before,
        "the rolled-back capture left a trace"
    );
    assert!(
        repo.get(&store, &scope, derived.id)
            .await
            .unwrap()
            .is_none(),
        "the rolled-back memory is readable"
    );

    // The same capture without the poisoned statement lands whole.
    let mut txn = TxnBuilder::new();
    repo.insert(
        &mut txn,
        &common::admit(&derived),
        &derived.provenance,
        &EmbeddingTarget::observe(&store).await.unwrap(),
        &common::work(&derived),
    )
    .unwrap();
    store.txn(txn.into_statements()).await.unwrap();

    let stored = repo.get(&store, &scope, derived.id).await.unwrap().unwrap();
    assert_eq!(stored, derived, "the record did not round-trip");
    assert_eq!(
        ProvenanceRepo::get(&store, &scope, derived.id)
            .await
            .unwrap()
            .unwrap(),
        derived.provenance,
        "the provenance row did not round-trip"
    );
    assert_eq!(
        ProvenanceRepo::parents(&store, &scope, derived.id)
            .await
            .unwrap(),
        parents,
        "the derivation rows lost their order"
    );
    assert_eq!(rows(&store, "outbox").await, 3, "the outbox work is staged");

    fixture.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b3_b9_fr003_a_read_for_one_scope_never_returns_another() {
    let fixture = common::Fixture::migrated().await;
    let store = fixture.handle();
    let repo = MemoryRepo::new();
    let alice = common::scope("alice");
    let bob = common::scope("bob");

    // Identical content in both scopes. Both land: the unique index is per
    // scope, and since spec 014 B-1 the digest mixes the scope in as well, so
    // the two rows do not even contend for the same value.
    let mut ids = Vec::new();
    for scope in [&alice, &bob] {
        let memory = common::memory(scope, "the same sentence in both scopes", 5_000);
        let mut txn = TxnBuilder::new();
        repo.insert(
            &mut txn,
            &common::admit(&memory),
            &memory.provenance,
            &EmbeddingTarget::observe(&store).await.unwrap(),
            &common::work(&memory),
        )
        .unwrap();
        store.txn(txn.into_statements()).await.unwrap();
        ids.push(memory.id);
    }
    let (alice_id, bob_id) = (ids[0], ids[1]);
    assert_eq!(rows(&store, "memory").await, 2);

    assert!(
        repo.get(&store, &alice, bob_id).await.unwrap().is_none(),
        "alice read bob's memory by id"
    );
    assert!(
        repo.get(&store, &alice, alice_id).await.unwrap().is_some(),
        "alice cannot read her own memory"
    );

    let listing = repo
        .list(&store, &key(), &alice, &MemoryFilter::all(), 50, None)
        .await
        .unwrap();
    assert_eq!(listing.memories.len(), 1);
    assert_eq!(listing.memories[0].id, alice_id);

    assert!(
        ProvenanceRepo::get(&store, &alice, bob_id)
            .await
            .unwrap()
            .is_none(),
        "alice read bob's provenance"
    );

    // A fingerprint resolves to its own scope's holder and to nothing in the
    // other scope.
    //
    // Until spec 014 landed, the digest was over the kind and the body alone
    // (012 D-4), so identical content in two scopes produced one value and
    // this read asserted that the *column predicate* kept the scopes apart.
    // 014 B-1 mixes the scope into the digest itself, which makes the same
    // isolation hold one layer earlier, so the assertion is made at both
    // layers here rather than only at the one that still applies: each scope
    // resolves its own, and neither resolves the other's, which is strictly
    // more than the read this replaces asked for (014 D-10).
    let alice_fingerprint =
        aicortex_store::fingerprint(&repo.get(&store, &alice, alice_id).await.unwrap().unwrap());
    let bob_fingerprint =
        aicortex_store::fingerprint(&repo.get(&store, &bob, bob_id).await.unwrap().unwrap());
    assert_ne!(
        alice_fingerprint, bob_fingerprint,
        "the same sentence in two scopes is two fingerprints (014 B-1)"
    );
    assert_eq!(
        repo.fingerprint_holder(&store, &alice, &alice_fingerprint)
            .await
            .unwrap(),
        Some(alice_id)
    );
    assert_eq!(
        repo.fingerprint_holder(&store, &bob, &bob_fingerprint)
            .await
            .unwrap(),
        Some(bob_id)
    );
    assert_eq!(
        repo.fingerprint_holder(&store, &bob, &alice_fingerprint)
            .await
            .unwrap(),
        None,
        "bob's scope resolved alice's fingerprint"
    );
    assert_eq!(
        repo.fingerprint_holder(&store, &alice, &bob_fingerprint)
            .await
            .unwrap(),
        None,
        "alice's scope resolved bob's fingerprint"
    );

    assert_eq!(Counters::stats(&store, &alice).await.unwrap().total, 1);
    assert_eq!(Counters::stats(&store, &bob).await.unwrap().total, 1);

    assert_eq!(
        ScopeRepo::get(&store, &alice).await.unwrap().unwrap().scope,
        alice
    );

    // B-9: a derivation that names a parent in another scope is not a
    // relationship this system exposes. The row is written (nothing here
    // reaches across scopes to check it), and the read does not return it.
    let mut cross = common::memory(&alice, "derived across the boundary", 6_000);
    cross.provenance = cross.provenance.clone().derived(
        vec![bob_id, alice_id],
        ExtractorVersion::new("test-extractor", "1").unwrap(),
    );
    let mut txn = TxnBuilder::new();
    repo.insert(
        &mut txn,
        &common::admit(&cross),
        &cross.provenance,
        &EmbeddingTarget::observe(&store).await.unwrap(),
        &common::work(&cross),
    )
    .unwrap();
    store.txn(txn.into_statements()).await.unwrap();
    assert_eq!(
        ProvenanceRepo::parents(&store, &alice, cross.id)
            .await
            .unwrap(),
        vec![alice_id],
        "a parent in another scope was reachable through the derivation"
    );

    fixture.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b7_fr004_five_thousand_rows_page_exactly_once_each() {
    const ROWS: usize = 5_000;
    const PAGE: u32 = 250;

    let fixture = common::Fixture::migrated().await;
    let store = fixture.handle();
    let repo = MemoryRepo::new();
    let scope = common::scope("pager");

    // Ten rows share each `created`, so the `(created desc, id desc)` order
    // is exercised on its tiebreaker rather than only on its leading column.
    let mut expected = HashSet::with_capacity(ROWS);
    let embedding = EmbeddingTarget::observe(&store).await.unwrap();
    let mut txn = TxnBuilder::new();
    for index in 0..ROWS {
        let memory = common::memory(
            &scope,
            &format!("memory {index}"),
            100_000 + index as u64 / 10,
        );
        repo.insert(
            &mut txn,
            &common::admit(&memory),
            &memory.provenance,
            &embedding,
            &common::work(&memory),
        )
        .unwrap();
        expected.insert(memory.id);
        if index % 500 == 499 {
            store
                .txn(std::mem::take(&mut txn).into_statements())
                .await
                .unwrap();
        }
    }
    assert!(txn.is_empty(), "every batch was submitted");
    assert_eq!(expected.len(), ROWS);

    let filter = MemoryFilter::active();
    let mut seen: Vec<MemoryId> = Vec::with_capacity(ROWS);
    let mut cursor: Option<String> = None;
    let mut pages = 0;
    loop {
        let listing = repo
            .list(&store, &key(), &scope, &filter, PAGE, cursor.as_deref())
            .await
            .unwrap();
        seen.extend(listing.memories.iter().map(|memory| memory.id));
        pages += 1;

        // The concurrent insert of FR-004: a row lands in the middle of the
        // range while the caller is three pages in.
        if pages == 3 {
            let late = common::memory(&scope, "landed while paging", 100_250);
            let mut txn = TxnBuilder::new();
            repo.insert(
                &mut txn,
                &common::admit(&late),
                &late.provenance,
                &EmbeddingTarget::observe(&store).await.unwrap(),
                &common::work(&late),
            )
            .unwrap();
            store.txn(txn.into_statements()).await.unwrap();
        }

        match listing.next {
            Some(next) => cursor = Some(next),
            None => break,
        }
        assert!(pages < 100, "the listing did not terminate");
    }

    let unique: HashSet<MemoryId> = seen.iter().copied().collect();
    assert_eq!(
        unique.len(),
        seen.len(),
        "a row was returned on more than one page"
    );
    let missing: Vec<&MemoryId> = expected.iter().filter(|id| !unique.contains(id)).collect();
    assert!(
        missing.is_empty(),
        "{} of the {ROWS} rows were never returned",
        missing.len()
    );

    // Ordering: newest first, ties broken by the id, descending.
    let ordered = repo
        .list(&store, &key(), &scope, &filter, 20, None)
        .await
        .unwrap();
    let keys: Vec<(u64, MemoryId)> = ordered
        .memories
        .iter()
        .map(|memory| (memory.created.get(), memory.id))
        .collect();
    let mut sorted = keys.clone();
    sorted.sort_by(|left, right| right.cmp(left));
    assert_eq!(keys, sorted, "the page is not in (created desc, id desc)");

    fixture.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b7_fr005_a_cursor_is_bound_to_its_scope_and_its_filter() {
    let fixture = common::Fixture::migrated().await;
    let store = fixture.handle();
    let repo = MemoryRepo::new();
    let alice = common::scope("cursor-alice");
    let bob = common::scope("cursor-bob");

    for scope in [&alice, &bob] {
        for index in 0..4u64 {
            let memory = common::memory_of_kind(
                scope,
                &format!("row {index}"),
                9_000 + index,
                MemoryKind::Fact,
            );
            let mut txn = TxnBuilder::new();
            repo.insert(
                &mut txn,
                &common::admit(&memory),
                &memory.provenance,
                &EmbeddingTarget::observe(&store).await.unwrap(),
                &common::work(&memory),
            )
            .unwrap();
            store.txn(txn.into_statements()).await.unwrap();
        }
    }

    let filter_x = MemoryFilter::active();
    let filter_y = MemoryFilter::active().of_kind(MemoryKind::Fact);
    let page = repo
        .list(&store, &key(), &alice, &filter_x, 2, None)
        .await
        .unwrap();
    let cursor = page.next.expect("a full page continues");

    // It works where it was issued.
    let next = repo
        .list(&store, &key(), &alice, &filter_x, 2, Some(&cursor))
        .await
        .unwrap();
    assert_eq!(next.memories.len(), 2);

    // FR-005: not under another filter.
    let refused = repo
        .list(&store, &key(), &alice, &filter_y, 2, Some(&cursor))
        .await;
    assert!(
        matches!(refused, Err(Error::Validation(_))),
        "a cursor from filter X was accepted under filter Y: {refused:?}"
    );

    // Nor in another scope, even though the row ids would resolve there.
    let refused = repo
        .list(&store, &key(), &bob, &filter_x, 2, Some(&cursor))
        .await;
    assert!(
        matches!(refused, Err(Error::Validation(_))),
        "alice's cursor was accepted in bob's listing: {refused:?}"
    );

    // Nor tampered with: every single-character edit is refused.
    for position in 0..cursor.len() {
        let mut bytes = cursor.clone().into_bytes();
        bytes[position] = if bytes[position] == b'A' { b'B' } else { b'A' };
        let tampered = String::from_utf8(bytes).unwrap();
        if tampered == cursor {
            continue;
        }
        let refused = repo
            .list(&store, &key(), &alice, &filter_x, 2, Some(&tampered))
            .await;
        assert!(
            matches!(refused, Err(Error::Validation(_))),
            "a cursor edited at {position} was accepted"
        );
    }

    // Nor under another key: a cursor is not a bearer of its own authority.
    let other_key = CursorKey::new([1u8; CursorKey::BYTES]);
    let refused = repo
        .list(&store, &other_key, &alice, &filter_x, 2, Some(&cursor))
        .await;
    assert!(
        matches!(refused, Err(Error::Validation(_))),
        "a cursor signed by another key was accepted"
    );

    // And it round-trips the position it names.
    let scope_id = ScopeId::of(&alice);
    let decoded = Cursor::decode(&cursor, &key(), &scope_id, &filter_x).unwrap();
    assert_eq!(decoded.created, page.memories[1].created);
    assert_eq!(decoded.id, page.memories[1].id);
    assert_eq!(
        Cursor::new(decoded.created, decoded.id).encode(&key(), &scope_id, &filter_x),
        cursor,
        "encoding is not deterministic"
    );

    // There is no offset paging to fall back on.
    for limit in [0, aicortex_store::MAX_PAGE_ROWS + 1] {
        let refused = repo
            .list(&store, &key(), &alice, &filter_x, limit, None)
            .await;
        assert!(
            matches!(refused, Err(Error::Validation(_))),
            "a page of {limit} rows was accepted"
        );
    }

    fixture.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b6_fr006_stats_is_one_bounded_statement_over_the_counters() {
    let fixture = common::Fixture::migrated().await;
    let store = fixture.handle();
    let repo = MemoryRepo::new();
    let scope = common::scope("counted");

    for (index, kind) in [MemoryKind::Fact, MemoryKind::Task, MemoryKind::Fact]
        .into_iter()
        .enumerate()
    {
        let memory = common::memory_of_kind(
            &scope,
            &format!("counted {index}"),
            7_000 + index as u64,
            kind,
        );
        let mut txn = TxnBuilder::new();
        repo.insert(
            &mut txn,
            &common::admit(&memory),
            &memory.provenance,
            &EmbeddingTarget::observe(&store).await.unwrap(),
            &common::work(&memory),
        )
        .unwrap();
        store.txn(txn.into_statements()).await.unwrap();
    }

    let stats = Counters::stats(&store, &scope).await.unwrap();
    assert_eq!(stats.total, 3);
    assert_eq!(stats.by_kind.get("fact"), Some(&2));
    assert_eq!(stats.by_kind.get("task"), Some(&1));
    assert_eq!(stats.by_status.get("active"), Some(&3));

    // FR-006, by statement count: `stats` runs exactly one statement.
    let statement = Counters::stats_statement(&scope);
    assert_eq!(
        statement.sql.matches(';').count(),
        0,
        "stats is more than one statement: {}",
        statement.sql
    );

    // FR-006, by plan: nothing in it touches the memory table, so its cost is
    // a property of the taxonomies rather than of how many memories exist.
    let plan: Vec<Plan> = store
        .query(
            format!("EXPLAIN QUERY PLAN {}", statement.sql),
            statement.params.clone(),
        )
        .await
        .unwrap();
    assert!(!plan.is_empty(), "the planner said nothing");
    for step in &plan {
        assert!(
            step.detail.contains("scope_counter"),
            "stats touches something other than the counters: {}",
            step.detail
        );
    }

    fixture.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b8_a_body_over_the_ceiling_is_refused_at_the_storage_boundary() {
    let fixture = common::Fixture::migrated().await;
    let store = fixture.handle();
    let scope = common::scope("oversized");

    let repo = MemoryRepo::new();
    assert_eq!(
        repo.max_body_bytes(),
        aicortex_store::DEFAULT_MAX_BODY_BYTES
    );

    // Over the default ceiling there is no `Admitted` to offer: the write gate
    // of spec 013 carries the same 64 KiB ceiling and refuses first, so this
    // branch of B-8 is now unreachable from outside rather than merely
    // guarded. That is what B-8 wanted ("a second check at the storage
    // boundary ... catches a future caller that bypassed the gate"): the
    // bypass no longer typechecks, and the storage check below still fires
    // against a caller who narrowed the repository under an already admitted
    // body.
    let oversized = common::memory(
        &scope,
        &"x".repeat(aicortex_store::DEFAULT_MAX_BODY_BYTES + 1),
        8_000,
    );
    assert!(
        common::verdict(&oversized).admitted().is_none(),
        "the gate admitted a body over the store's own ceiling"
    );

    // Exactly at the ceiling is admitted.
    let at_ceiling = common::memory(
        &scope,
        &"x".repeat(aicortex_store::DEFAULT_MAX_BODY_BYTES),
        8_001,
    );
    let mut txn = TxnBuilder::new();
    repo.insert(
        &mut txn,
        &common::admit(&at_ceiling),
        &at_ceiling.provenance,
        &EmbeddingTarget::observe(&store).await.unwrap(),
        &common::work(&at_ceiling),
    )
    .unwrap();
    store.txn(txn.into_statements()).await.unwrap();

    // A lowered ceiling refuses what the default admitted (B-8: configured).
    let strict = MemoryRepo::new().with_max_body_bytes(16);
    let mut txn = TxnBuilder::new();
    let refused = strict.insert(
        &mut txn,
        &common::admit(&at_ceiling),
        &at_ceiling.provenance,
        &EmbeddingTarget::observe(&store).await.unwrap(),
        &common::work(&at_ceiling),
    );
    assert!(matches!(refused, Err(Error::Validation(_))));
    assert!(
        txn.is_empty(),
        "a refused capture staged {} statements",
        txn.len()
    );

    // The title counts, as it does in the gate (013 D-15).
    let strict = MemoryRepo::new().with_max_body_bytes(8);
    for (title, refused) in [("four", false), ("fives", true)] {
        let mut titled = common::memory(&scope, "text", 8_003);
        titled.body.title = Some(title.to_owned());
        let mut txn = TxnBuilder::new();
        let outcome = strict.insert(
            &mut txn,
            &common::admit(&titled),
            &titled.provenance,
            &EmbeddingTarget::observe(&store).await.unwrap(),
            &common::work(&titled),
        );
        assert_eq!(outcome.is_err(), refused, "{title}");
        assert_eq!(txn.is_empty(), refused, "{title}");
    }

    // And the provenance offered must be the record's own (D-2).
    let other = common::memory(&scope, "another memory", 8_002);
    let mut txn = TxnBuilder::new();
    let refused = repo.insert(
        &mut txn,
        &common::admit(&at_ceiling),
        &other.provenance,
        &EmbeddingTarget::observe(&store).await.unwrap(),
        &common::work(&at_ceiling),
    );
    assert!(
        matches!(refused, Err(Error::Validation(_))),
        "a memory was staged with somebody else's provenance"
    );

    fixture.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b2_the_fingerprint_index_refuses_a_duplicate_within_a_scope() {
    let fixture = common::Fixture::migrated().await;
    let store = fixture.handle();
    let repo = MemoryRepo::new();
    let scope = common::scope("duplicate");

    let first = common::memory(&scope, "one sentence, written twice", 9_500);
    let mut txn = TxnBuilder::new();
    repo.insert(
        &mut txn,
        &common::admit(&first),
        &first.provenance,
        &EmbeddingTarget::observe(&store).await.unwrap(),
        &common::work(&first),
    )
    .unwrap();
    store.txn(txn.into_statements()).await.unwrap();

    // The uniqueness read finds it through the leader before the write is
    // attempted (B-5), and the index refuses the write if a caller ignores
    // the answer.
    let fingerprint = aicortex_store::fingerprint(&first);
    assert_eq!(
        repo.fingerprint_holder(&store, &scope, &fingerprint)
            .await
            .unwrap(),
        Some(first.id)
    );

    let second = common::memory(&scope, "one sentence, written twice", 9_600);
    assert_ne!(second.id, first.id);
    let mut txn = TxnBuilder::new();
    repo.insert(
        &mut txn,
        &common::admit(&second),
        &second.provenance,
        &EmbeddingTarget::observe(&store).await.unwrap(),
        &common::work(&second),
    )
    .unwrap();
    assert!(
        store.txn(txn.into_statements()).await.is_err(),
        "the unique index admitted a duplicate"
    );
    assert_eq!(rows(&store, "memory").await, 1);

    // A different status filter still finds the row it asks for.
    let listing = repo
        .list(
            &store,
            &key(),
            &scope,
            &MemoryFilter {
                status: Some(StatusFilter::Quarantined),
                kind: None,
            },
            10,
            None,
        )
        .await
        .unwrap();
    assert!(listing.memories.is_empty(), "nothing is quarantined here");
    assert!(listing.next.is_none());

    fixture.shutdown().await;
}

#[test]
fn a_scope_id_is_derived_and_distinguishes_every_shape() {
    let owner = common::sub("shapes");
    let personal = aicortex_types::Scope::personal(owner.clone());
    let project = aicortex_types::Scope::project(
        owner.clone(),
        aicortex_types::ProjectKey::new("apollo").unwrap(),
    );
    let shared = aicortex_types::Scope::shared(
        owner.clone(),
        aicortex_types::ShareKey::new("apollo").unwrap(),
    );

    let ids = [
        ScopeId::of(&personal),
        ScopeId::of(&project),
        ScopeId::of(&shared),
        ScopeId::of(&aicortex_types::Scope::personal(common::sub("other"))),
    ];
    let unique: HashSet<&str> = ids.iter().map(ScopeId::as_str).collect();
    assert_eq!(unique.len(), ids.len(), "two scopes share an id: {ids:?}");
    assert_eq!(
        ScopeId::of(&personal),
        ScopeId::of(&aicortex_types::Scope::personal(owner)),
        "the same scope derived two ids"
    );
}

#[test]
fn a_cursor_carries_nothing_a_reader_can_use() {
    let scope = ScopeId::of(&common::scope("opaque"));
    let filter = MemoryFilter::all();
    let id = MemoryId::now_v7();
    let cursor = Cursor::new(UnixSeconds::new(1_700_000_000), id).encode(&key(), &scope, &filter);

    assert!(
        !cursor.contains(&id.to_string()),
        "the cursor spells its id out"
    );
    assert!(
        !cursor.contains('=') && !cursor.contains('+') && !cursor.contains('/'),
        "the cursor is not base64url without padding: {cursor}"
    );
    assert!(
        Cursor::decode("not a cursor", &key(), &scope, &filter).is_err(),
        "an arbitrary string decoded"
    );
    assert!(
        Cursor::decode("", &key(), &scope, &filter).is_err(),
        "the empty string decoded"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_conversation_reference_round_trips_and_selects_turns_in_order() {
    let fixture = common::Fixture::migrated().await;
    let store = fixture.handle();
    let repo = MemoryRepo::new();
    let scope = common::scope("conversation");
    let id = ConversationId::new("c1").unwrap();

    // Written out of order, so the read's order is the turn number's.
    let mut stored = Vec::new();
    for (position, turn) in [3_u32, 1, 2].into_iter().enumerate() {
        let mut memory =
            common::memory(&scope, &format!("message {turn}"), 5_000 + position as u64);
        memory.provenance = memory
            .provenance
            .clone()
            .in_conversation(ConversationRef::new(id.clone(), turn).unwrap());
        let mut txn = TxnBuilder::new();
        repo.insert(
            &mut txn,
            &common::admit(&memory),
            &memory.provenance,
            &EmbeddingTarget::observe(&store).await.unwrap(),
            &common::work(&memory),
        )
        .unwrap();
        store.txn(txn.into_statements()).await.unwrap();
        stored.push((turn, memory));
    }
    let plain = common::memory(&scope, "not a message", 5_100);
    let mut txn = TxnBuilder::new();
    repo.insert(
        &mut txn,
        &common::admit(&plain),
        &plain.provenance,
        &EmbeddingTarget::observe(&store).await.unwrap(),
        &common::work(&plain),
    )
    .unwrap();
    store.txn(txn.into_statements()).await.unwrap();

    for (_, memory) in &stored {
        assert_eq!(
            ProvenanceRepo::get(&store, &scope, memory.id)
                .await
                .unwrap()
                .unwrap(),
            memory.provenance,
            "the conversation reference did not round-trip through its columns"
        );
    }
    assert_eq!(
        ProvenanceRepo::get(&store, &scope, plain.id)
            .await
            .unwrap()
            .unwrap()
            .conversation,
        None
    );

    let source = SourceSystem::new("test").unwrap();
    let all = ProvenanceRepo::conversation_turns(&store, &scope, &source, &id, TurnRange::All)
        .await
        .unwrap();
    let order: Vec<&str> = all.iter().map(|memory| memory.body.text.as_str()).collect();
    assert_eq!(order, ["message 1", "message 2", "message 3"]);
    let between = ProvenanceRepo::conversation_turns(
        &store,
        &scope,
        &source,
        &id,
        TurnRange::Between { first: 2, last: 9 },
    )
    .await
    .unwrap();
    assert_eq!(between.len(), 2);

    fixture.shutdown().await;
}

/// D-6: the id is the SHA-256 of the owner, the kind and the key, separated by
/// `0x1f`. Every stored row is found by it, so the values are written out.
#[test]
fn d6_a_scope_id_does_not_change() {
    let owner = rahi_types::Sub::new("pinned");
    let project = aicortex_types::ProjectKey::new("apollo").unwrap();
    let shared = aicortex_types::ShareKey::new("apollo").unwrap();
    for (scope, id) in [
        (
            aicortex_types::Scope::personal(owner.clone()),
            "c1a746eb9a2037d075cf4671248fef8537fc96334db985fb14b51815071bc588",
        ),
        (
            aicortex_types::Scope::project(owner.clone(), project),
            "6a1a5ad2ea339f0ff26434df14664be62577a8f7cf3cb1d77e00277e14adbf70",
        ),
        (
            aicortex_types::Scope::shared(owner, shared),
            "be7e093fdb51a007550620561881f245d8bebf1f7adb03903d55355a6e4072e7",
        ),
    ] {
        assert_eq!(ScopeId::of(&scope).as_str(), id, "{scope}");
    }
}

/// B-7: a listing filtered by kind holds that kind alone, on every page.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b7_a_listing_by_kind_holds_that_kind_alone() {
    let fixture = common::Fixture::migrated().await;
    let store = fixture.handle();
    let repo = MemoryRepo::new();
    let scope = common::scope("kinds");
    let mut txn = TxnBuilder::new();
    let mut facts = Vec::new();
    for index in 0..6_u64 {
        let mut memory = common::memory(&scope, &format!("memory {index}"), 9_000 + index);
        memory.kind = if index % 2 == 0 {
            facts.push(memory.id);
            MemoryKind::Fact
        } else {
            MemoryKind::Observation
        };
        repo.insert(
            &mut txn,
            &common::admit(&memory),
            &memory.provenance,
            &EmbeddingTarget::observe(&store).await.unwrap(),
            &common::work(&memory),
        )
        .unwrap();
    }
    store.txn(txn.into_statements()).await.unwrap();
    facts.reverse();

    let filter = MemoryFilter::active().of_kind(MemoryKind::Fact);
    let mut seen = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let page = repo
            .list(&store, &key(), &scope, &filter, 2, cursor.as_deref())
            .await
            .unwrap();
        seen.extend(page.memories.iter().map(|memory| memory.id));
        cursor = page.next;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(seen, facts, "newest first, and no other kind");
    fixture.shutdown().await;
}

/// D-15: a cluster of which one node has lost its port is opened again, and the nodes that
/// wait for that one are not waited for.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn d15_a_cluster_that_loses_a_port_is_opened_again() {
    let (taken, attempts) = (std::sync::Mutex::new(None), std::sync::Mutex::new(0));
    let opened = common::three_nodes_after(|attempt, configs| {
        *attempts.lock().unwrap() = attempt + 1;
        if attempt == 0 {
            let port = configs.first().unwrap().raft_addr;
            *taken.lock().unwrap() = Some(std::net::TcpListener::bind(port).unwrap());
        }
    });
    let nodes = tokio::time::timeout(std::time::Duration::from_secs(120), opened)
        .await
        .expect("the attempt ends with the lost port");
    assert!(*attempts.lock().unwrap() > 1);
    assert_eq!(nodes.len(), 3);
    for (store, _) in &nodes {
        store.shutdown().await.unwrap();
    }
}
