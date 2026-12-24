//! The import tables (spec 042 D-17 to D-21): what an erasure does to them,
//! that a transaction holds only at its own position, and that a link never
//! closes a circle.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod common;

use aicortex_store::{
    Authority, Counters, Eraser, Erasure, ImportPosition, ImportRepo, Lifecycle, MappedGraph,
    MemoryRepo, NotedRecord, ScopeId,
};
use aicortex_types::{MemoryId, Scope, Status};
use rahi_store::{Statement, TxnBuilder, Value};
use rahi_types::{Error, UnixSeconds};

const NOW: UnixSeconds = UnixSeconds::new(1_700_000_100);

fn original(number: u32) -> String {
    format!("00000000-0000-7000-8000-{number:012}")
}

/// Store a memory as an import does: with its mapping, a claim, and a note.
async fn import(node: &common::Node, repo: &ImportRepo, scope: &Scope, number: u32) -> MemoryId {
    let memory = common::memory(scope, &format!("Imported {number}."), 1_700_000_000);
    let id = memory.id;
    let mut txn = TxnBuilder::new();
    Lifecycle::new()
        .capture(
            &node.handle(),
            &mut txn,
            &common::admit(&memory),
            &common::work(&memory),
        )
        .await
        .unwrap();
    repo.stage_map(&mut txn, &original(number), id, true, None);
    repo.stage_claim(&mut txn, id, r#"{"ordinal":0,"actor":"PRIVATE"}"#);
    repo.stage_note(&mut txn, "memories", &original(number), "time_adjusted");
    node.handle().txn(txn.into_statements()).await.unwrap();
    id
}

async fn rows(node: &common::Node, scope: &Scope) -> [u64; 4] {
    let scope = || vec![Value::from(&ScopeId::of(scope))];
    [
        common::count(
            node,
            "SELECT COUNT(*) AS count FROM import_run WHERE scope_id = ?1",
            scope(),
        )
        .await,
        common::count(
            node,
            "SELECT COUNT(*) AS count FROM import_map WHERE scope_id = ?1",
            scope(),
        )
        .await,
        common::count(
            node,
            "SELECT COUNT(*) AS count FROM import_note WHERE scope_id = ?1",
            scope(),
        )
        .await,
        common::count(
            node,
            "SELECT COUNT(*) AS count FROM import_erased WHERE scope_id = ?1",
            scope(),
        )
        .await,
    ]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn erasure_replaces_a_mapping_by_a_marker_no_id_can_be_read_from() {
    let node = common::node().await;
    let store = node.handle();
    let (alice, bob) = (common::scope("alice"), common::scope("bob"));
    let (one, two) = (
        ImportRepo::new(&alice, "sha256:one"),
        ImportRepo::new(&alice, "sha256:two"),
    );
    let bobs = ImportRepo::new(&bob, "sha256:one");
    for (repo, scope) in [(&one, &alice), (&two, &alice), (&bobs, &bob)] {
        repo.open(&store, &scope.owner, NOW).await.unwrap();
    }
    let first = import(&node, &one, &alice, 1).await;
    import(&node, &one, &alice, 2).await;
    import(&node, &bobs, &bob, 1).await;
    // A second archive has the same memory.
    let mut txn = TxnBuilder::new();
    two.stage_map(&mut txn, &original(1), first, false, None);
    store.txn(txn.into_statements()).await.unwrap();
    assert_eq!(rows(&node, &alice).await, [2, 3, 2, 0]);
    assert!(one.seen(&store, &original(1)).await.unwrap().before);

    let authority = Authority::of(alice.owner.clone());
    Eraser::new()
        .erase(
            &store,
            &node.ledger,
            &Erasure {
                scope: &alice,
                memory: first,
                authority: &authority,
                cascade: false,
                at: NOW,
            },
        )
        .await
        .unwrap();
    assert_eq!(rows(&node, &alice).await, [2, 1, 1, 1]);
    let seen = one.seen(&store, &original(1)).await.unwrap();
    assert_eq!((seen.before, seen.erased_here), (false, true));
    let other = ImportRepo::new(&alice, "sha256:three");
    assert!(other.seen(&store, &original(1)).await.unwrap().erased_here);
    let guard = other.guard_erased(&[original(1)]).unwrap();
    assert!(store.txn(vec![guard]).await.is_err());
    let known = one.known(&store, &[original(1), original(3)]).await;
    assert_eq!(
        known.unwrap().into_iter().collect::<Vec<_>>(),
        [original(1)]
    );
    // A late note does not bring the id back.
    let mut txn = TxnBuilder::new();
    one.stage_note_known(&mut txn, &original(1), "decision");
    store.txn(txn.into_statements()).await.unwrap();
    for sql in [
        "SELECT COUNT(*) AS count FROM import_erased WHERE instr(marker, ?1) > 0",
        "SELECT COUNT(*) AS count FROM import_note WHERE record = ?1 AND scope_id <> ?2",
    ] {
        let params = vec![Value::from(original(1)), Value::from(&ScopeId::of(&bob))];
        let params = params.into_iter().take(sql.matches('?').count()).collect();
        assert_eq!(common::count(&node, sql, params).await, 0, "{sql}");
    }

    Eraser::new()
        .erase_scope(&store, &node.ledger, &alice, &authority, 100, NOW)
        .await
        .unwrap();
    assert_eq!(rows(&node, &alice).await, [0, 0, 0, 2]);
    assert_eq!(rows(&node, &bob).await, [1, 1, 1, 0]);
    let claimed = "SELECT COUNT(*) AS count FROM memory_source WHERE claimed IS NOT NULL";
    assert_eq!(common::count(&node, claimed, vec![]).await, 1);
    assert!(!bobs.seen(&store, &original(2)).await.unwrap().erased_here);
    node.shutdown().await;
}

/// A binary from before migration 24 erases a memory and leaves its mapping,
/// and no marker. The memory's row is then a tombstone. Foreign keys keep a
/// row from being removed, so a mapping to no row at all is made here by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mapping_whose_memory_is_gone_counts_as_erased() {
    let node = common::node().await;
    let store = node.handle();
    let alice = common::scope("alice");
    let repo = ImportRepo::new(&alice, "sha256:one");
    repo.open(&store, &alice.owner, NOW).await.unwrap();
    let other = ImportRepo::new(&alice, "sha256:two");
    let erased = import(&node, &repo, &alice, 1).await;
    let removed = import(&node, &repo, &alice, 2).await;
    import(&node, &repo, &alice, 3).await;
    // What the older binary knows of: the row and its source log.
    store
        .txn(vec![
            Statement::with_params(
                "UPDATE memory SET status = 'erased', record = '{}' WHERE id = ?1",
                vec![Value::from(erased.to_string())],
            ),
            Statement::with_params(
                "DELETE FROM memory_source WHERE memory_id = ?1",
                vec![Value::from(erased.to_string())],
            ),
            Statement::with_params(
                "UPDATE import_map SET local_id = ?1 WHERE local_id = ?2",
                vec![
                    Value::from(MemoryId::now_v7().to_string()),
                    Value::from(removed.to_string()),
                ],
            ),
        ])
        .await
        .unwrap();
    assert_eq!(rows(&node, &alice).await[3], 0, "no marker was left");
    for number in [1, 2] {
        // The archive that brought it, and any later one with that id.
        for repo in [&repo, &other] {
            let seen = repo.seen(&store, &original(number)).await.unwrap();
            assert!(seen.erased_here, "{number}");
            let guard = repo.guard_erased(&[original(number)]).unwrap();
            assert!(store.txn(vec![guard]).await.is_err(), "{number}");
        }
    }
    let seen = other.seen(&store, &original(3)).await.unwrap();
    assert!(!seen.before && !seen.erased_here, "{seen:?}");
    let guard = other.guard_erased(&[original(3)]).unwrap();
    store.txn(vec![guard]).await.unwrap();
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_transaction_holds_only_at_the_position_it_started_from() {
    let node = common::node().await;
    let store = node.handle();
    let alice = common::scope("alice");
    let repo = ImportRepo::new(&alice, "sha256:one");
    assert!(repo.position(&store).await.unwrap().is_none());
    let start = repo.open(&store, &alice.owner, NOW).await.unwrap();
    assert_eq!(start, ImportPosition::default());
    let next = ImportPosition {
        phase: 0,
        part: 1,
        line: 7,
    };
    let step = |from| vec![repo.guard(from), repo.advance(next, false, NOW)];
    store.txn(step(start)).await.unwrap();
    assert!(store.txn(step(start)).await.is_err(), "it moved on");
    // Opening it again goes on from there.
    let again = repo.open(&store, &alice.owner, NOW).await.unwrap();
    assert_eq!(again, next);

    let mut txn = TxnBuilder::new();
    for number in [1, 1, 2] {
        repo.stage_note(&mut txn, "memories", &original(number), "decision");
    }
    store.txn(txn.into_statements()).await.unwrap();
    let totals = repo.totals(&store).await.unwrap();
    assert_eq!(totals.notes["decision"], (2, 3));
    let page = repo.noted(&store, "decision", None, 1).await.unwrap();
    let expected = |number, count| NotedRecord {
        kind: "memories".to_owned(),
        record: original(number),
        count,
    };
    assert_eq!(page, [expected(1, 2)]);
    let page = repo.noted(&store, "decision", page.first(), 1).await;
    assert_eq!(page.unwrap(), [expected(2, 1)]);
    let none = repo.noted(&store, "decision", None, 0).await;
    assert!(matches!(none, Err(Error::Validation(_))));
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_link_supersedes_unless_it_would_close_a_circle() {
    let node = common::node().await;
    let store = node.handle();
    let alice = common::scope("alice");
    let repo = ImportRepo::new(&alice, "sha256:one");
    repo.open(&store, &alice.owner, NOW).await.unwrap();
    let old = import(&node, &repo, &alice, 1).await;
    let new = import(&node, &repo, &alice, 2).await;
    let mut txn = TxnBuilder::new();
    for id in [old, new] {
        Lifecycle::set_valid_until(&mut txn, &alice, id, Some(NOW));
    }
    store.txn(txn.into_statements()).await.unwrap();
    let due = Lifecycle::new().expire_due(&store, &alice, NOW, 10).await;
    assert_eq!(due.unwrap().memories, 2);

    let mut txn = TxnBuilder::new();
    repo.stage_link(&mut txn, &original(1), old, Some(new), "unresolved");
    repo.stage_link(&mut txn, &original(2), new, Some(old), "unresolved");
    store.txn(txn.into_statements()).await.unwrap();
    let state = async |id| {
        let found = MemoryRepo::new().get(&store, &alice, id).await.unwrap();
        found.unwrap().status
    };
    assert_eq!(state(old).await, Status::Superseded(new));
    assert_eq!(state(new).await, Status::Expired);
    let noted = repo.noted(&store, "unresolved", None, 10).await.unwrap();
    assert_eq!(noted.len(), 1);
    assert_eq!(noted[0].record, original(2));
    let stats = Counters::stats(&store, &alice).await.unwrap();
    assert_eq!(stats.by_status["superseded"], 1);
    assert_eq!(stats.by_status["expired"], 1);
    node.shutdown().await;
}

/// What an import may take from a memory for the graph (D-34): only from one it
/// stored that is neither erased nor held back, and only while none is erased.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_memory_speaks_for_the_graph_only_while_it_may() {
    let node = common::node().await;
    let store = node.handle();
    let alice = common::scope("alice");
    let repo = ImportRepo::new(&alice, "sha256:one");
    let mut ids = Vec::new();
    for number in 1..=4 {
        ids.push(import(&node, &repo, &alice, number).await);
    }
    // The second was here before, and the third is held back.
    let of = |id: MemoryId| {
        vec![
            Value::from(&ScopeId::of(&alice)),
            Value::from(id.to_string()),
        ]
    };
    for (sql, id) in [
        (
            "UPDATE import_map SET created = 0 WHERE scope_id = ?1 AND local_id = ?2",
            ids[1],
        ),
        (
            "UPDATE memory SET status = 'quarantined' WHERE scope_id = ?1 AND id = ?2",
            ids[2],
        ),
    ] {
        store
            .txn(vec![Statement::with_params(sql, of(id))])
            .await
            .unwrap();
    }
    let originals: Vec<String> = (1..=5).map(original).collect();
    let ranges: Vec<_> = originals.iter().map(|id| (id.as_str(), 0, 8)).collect();
    let said = async || {
        let found = repo.surfaces(&store, &ranges).await.unwrap();
        let found = found.into_iter();
        found
            .map(|(place, surface)| (place, surface.local, surface.said.as_ref().to_vec()))
            .collect::<Vec<_>>()
    };
    let word = |place: usize| {
        let place_sql = u32::try_from(place).unwrap();
        (place_sql, ids[place].to_string(), b"Imported".to_vec())
    };
    assert_eq!(said().await, [word(0), word(3)]);

    let before = repo.erasures(&store).await.unwrap();
    store.txn(vec![repo.guard_erasures(before)]).await.unwrap();
    let authority = Authority::of(alice.owner.clone()).because("subject_request");
    Eraser::new()
        .erase(
            &store,
            &node.ledger,
            &Erasure::new(&alice, ids[3], &authority, NOW),
        )
        .await
        .unwrap();
    assert_eq!(said().await, [word(0)]);
    let stale = store.txn(vec![repo.guard_erasures(before)]).await;
    assert!(
        stale.is_err(),
        "what was read before the erasure is not stored"
    );
    assert_eq!(repo.erasures(&store).await.unwrap(), before + 1);
    node.shutdown().await;
}

/// A mapping of the graph is of one kind, one archive and one scope, and an
/// entity waits for its merge until that merge was made.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mapping_of_the_graph_waits_until_its_merge_is_made() {
    let node = common::node().await;
    let store = node.handle();
    let (alice, bob) = (common::scope("alice"), common::scope("bob"));
    let repo = ImportRepo::new(&alice, "sha256:one");
    let mapped = |local: &str, awaits: Option<&str>| MappedGraph {
        local: local.to_owned(),
        created: true,
        awaits: awaits.map(str::to_owned),
    };
    let commit = async |txn: TxnBuilder| store.txn(txn.into_statements()).await.unwrap();
    let mut txn = TxnBuilder::new();
    repo.stage_graph(
        &mut txn,
        "entities",
        "a",
        &mapped("ent-a", Some("b")),
        false,
    );
    repo.stage_graph(
        &mut txn,
        "entities",
        "c",
        &mapped("ent-c", Some("b")),
        false,
    );
    // Nothing changed before it, so this merge was not made.
    txn.push(Statement::new("DELETE FROM import_note WHERE 0"));
    repo.stage_graph(&mut txn, "entity_merges", "m", &mapped("mrg-m", None), true);
    repo.stage_note_unchanged(&mut txn, "entity_merges", "m", "unresolved");
    repo.stage_joined(&mut txn, "a", "m");
    commit(txn).await;

    let keys = ["a", "c", "m"].map(str::to_owned);
    let found = repo.graph(&store, "entities", &keys).await.unwrap();
    assert_eq!(found.len(), 2);
    assert_eq!(found["a"], mapped("ent-a", Some("b")));
    assert!(
        repo.graph(&store, "entity_merges", &keys)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(repo.made(&store, "entities", "ent-a").await.unwrap());
    for other in [
        ImportRepo::new(&bob, "sha256:one"),
        ImportRepo::new(&alice, "sha256:two"),
    ] {
        assert!(
            other
                .graph(&store, "entities", &keys)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(!other.made(&store, "entities", "ent-a").await.unwrap());
    }

    let mut txn = TxnBuilder::new();
    repo.stage_graph(
        &mut txn,
        "entity_merges",
        "n",
        &mapped("mrg-n", None),
        false,
    );
    repo.stage_joined(&mut txn, "a", "n");
    txn.push(repo.note_unjoined("unresolved"));
    repo.stage_graph_dropped(&mut txn, "entities", "c");
    commit(txn).await;
    let found = repo.graph(&store, "entities", &keys).await.unwrap();
    assert_eq!(
        found.into_iter().collect::<Vec<_>>(),
        [("a".to_owned(), mapped("ent-a", None))]
    );
    let notes = common::count(
        &node,
        "SELECT COUNT(*) AS count FROM import_note WHERE scope_id = ?1 AND note = 'unresolved'
            AND (kind, record) IN (VALUES ('entity_merges', 'm'), ('entities', 'c'))",
        vec![Value::from(&ScopeId::of(&alice))],
    )
    .await;
    assert_eq!(notes, 2);
    node.shutdown().await;
}
