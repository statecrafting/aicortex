//! Captured queries in the store (spec 040 B-11, FR-008; 041 B-11, FR-008).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use aicortex_store::query_capture::{
    Capture, CaptureSetting, CapturedResult, DEFAULT_RETENTION_DAYS, MAX_PAGE, MAX_RETENTION_DAYS,
    MAX_ROWS, PURGE_ROWS, QueryCaptureRepo as Captures,
};
use aicortex_store::{Authority, Eraser, Erasure, Lifecycle, ScopeId, ScrubPattern};
use aicortex_types::{Memory, MemoryId, Scope, WorkKey};
use rahi_store::{Statement, TxnBuilder, Value};
use rahi_types::{Error, UnixSeconds};
use serde_json::json;

const NOW: u64 = 1_800_000_000;
const DAY: u64 = 86_400;

fn at(seconds: u64) -> UnixSeconds {
    UnixSeconds::new(seconds)
}

fn on(retention_days: u32) -> CaptureSetting {
    CaptureSetting {
        enabled: true,
        retention_days,
    }
}

async fn configure(node: &common::Node, scope: &Scope, setting: CaptureSetting) {
    Captures::configure(&node.handle(), scope, setting, &scope.owner, at(NOW))
        .await
        .unwrap();
}

async fn capture(node: &common::Node, scope: &Scope, query: &str, when: u64) -> Capture {
    let none = json!({});
    Captures::capture(&node.handle(), scope, query, &none, &[], &[], at(when))
        .await
        .unwrap()
}

async fn queries(node: &common::Node, scope: &Scope, when: u64) -> Vec<String> {
    let rows = Captures::page(&node.handle(), scope, None, MAX_PAGE, at(when))
        .await
        .unwrap();
    let count = Captures::count(&node.handle(), scope, at(when))
        .await
        .unwrap();
    assert_eq!(count, rows.len() as u64);
    rows.into_iter().map(|row| row.query).collect()
}

async fn held(node: &common::Node) -> u64 {
    let sql = "SELECT COUNT(*) AS count FROM query_capture";
    common::count(node, sql, vec![]).await
}

async fn results_held(node: &common::Node) -> u64 {
    let sql = "SELECT COUNT(*) AS count FROM query_capture_result";
    common::count(node, sql, vec![]).await
}

async fn remember(node: &common::Node, memory: &Memory) {
    let mut txn = TxnBuilder::new();
    let (admitted, work) = (common::admit(memory), common::work(memory));
    Lifecycle::new()
        .capture(&node.handle(), &mut txn, &admitted, &work)
        .await
        .unwrap();
    node.handle().txn(txn.into_statements()).await.unwrap();
}

/// A captured query that found `memories`, in this order.
async fn found(node: &common::Node, scope: &Scope, memories: &[MemoryId], when: u64) {
    let results: Vec<CapturedResult> = (1_u32..)
        .zip(memories)
        .map(|(rank, id)| CapturedResult {
            memory_id: *id,
            rank,
            score: 0.5,
        })
        .collect();
    let (store, none) = (node.handle(), json!({}));
    let kept = Captures::capture(&store, scope, "a query", &none, &results, &[], at(when)).await;
    assert_eq!(kept.unwrap(), Capture::Kept);
}

/// A credential's shape, put together here.
fn credential() -> String {
    ["ghp", "_", "9wQk2LmXr4Tb8Zc1Nd", "6Vf3Hs5Jg7Pa0Ye2Uu"].concat()
}

/// FR-008: a scope keeps nothing until its owner says so, and nothing after
/// the owner says stop. Another scope's setting changes neither.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr008_capture_is_off_until_the_owner_turns_it_on() {
    let node = common::node().await;
    let (alice, bob) = (common::scope("alice"), common::scope("bob"));
    let store = node.handle();
    let unset = Captures::setting(&store, &alice).await.unwrap();
    assert_eq!(unset, CaptureSetting::default());
    assert!(!unset.enabled);
    assert_eq!(unset.retention_days, DEFAULT_RETENTION_DAYS);
    assert_eq!(capture(&node, &alice, "one", NOW).await, Capture::Off);

    configure(&node, &alice, on(7)).await;
    assert_eq!(Captures::setting(&store, &alice).await.unwrap(), on(7));
    assert!(Captures::seems_enabled(&store, &alice).await.unwrap());
    assert!(!Captures::seems_enabled(&store, &bob).await.unwrap());
    assert_eq!(capture(&node, &alice, "two", NOW).await, Capture::Kept);
    assert_eq!(capture(&node, &bob, "three", NOW).await, Capture::Off);

    let off = CaptureSetting {
        enabled: false,
        retention_days: 7,
    };
    configure(&node, &alice, off).await;
    assert!(!Captures::seems_enabled(&store, &alice).await.unwrap());
    assert_eq!(capture(&node, &alice, "four", NOW).await, Capture::Off);
    assert_eq!(queries(&node, &alice, NOW).await, ["two"]);
    assert_eq!(held(&node).await, 1);
    node.shutdown().await;
}

/// FR-008: what is kept is the scrubbed text, the scrubbed filter, and the id,
/// rank and score of each result.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr008_a_query_is_kept_scrubbed() {
    let node = common::node().await;
    let alice = common::scope("alice");
    configure(&node, &alice, on(1)).await;
    let memory = common::memory(&alice, "Dana keeps the spare key", NOW);
    remember(&node, &memory).await;
    let results = [CapturedResult {
        memory_id: memory.id,
        rank: 1,
        score: 0.1 + 0.2,
    }];
    let entity = "01234567-89ab-4def-8123-456789012345";
    let filter = json!({
        "sources": ["ann@example.com", entity],
        "entities": [entity, format!("{entity}\u{200b}"), "0123456789"],
        "created_from": 1_700_000_000,
    });
    let added = [ScrubPattern::parse("BK-#+").unwrap()];
    // A character that shows as nothing does not keep an address.
    let query = "who mailed ann\u{200b}@example.com about BK-204 or 020 7946 0958? ";
    let kept = Captures::capture(
        &node.handle(),
        &alice,
        query,
        &filter,
        &results,
        &added,
        at(NOW),
    )
    .await
    .unwrap();
    assert_eq!(kept, Capture::Kept);

    let rows = Captures::page(&node.handle(), &alice, None, 10, at(NOW))
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].query,
        "who mailed [email] about [removed] or [phone]?"
    );
    assert_eq!(
        rows[0].filter,
        json!({
            // The same text is no id here, so its digits go like any others.
            "sources": ["[email]", "[phone]ab-4def-[number]"],
            "entities": [entity, entity, "[phone]"],
            "created_from": 1_700_000_000,
        })
    );
    assert_eq!(rows[0].results, results);
    assert_eq!(rows[0].captured, at(NOW));
    assert_eq!(rows[0].expires, at(NOW + DAY));
    node.shutdown().await;
}

/// FR-008: of a query with a credential nothing is kept, wherever it stands.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr008_a_query_with_a_credential_is_not_kept() {
    let node = common::node().await;
    let alice = common::scope("alice");
    configure(&node, &alice, on(1)).await;
    let query = format!("what is {} for?", credential());
    assert_eq!(
        capture(&node, &alice, &query, NOW).await,
        Capture::Credential
    );
    let (start, end) = query.split_at(16);
    let hidden = format!("{start}\u{200b}{end}");
    assert_eq!(
        capture(&node, &alice, &hidden, NOW).await,
        Capture::Credential
    );
    let filter = json!({ "entities": ["dana", credential()] });
    let store = node.handle();
    let outcome = Captures::capture(&store, &alice, "plain", &filter, &[], &[], at(NOW)).await;
    assert_eq!(outcome.unwrap(), Capture::Credential);
    assert_eq!(held(&node).await, 0);
    node.shutdown().await;
}

/// 041 D-6: the listing of a person's scopes goes by who owns the scope, and
/// not by who made its setting.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b11_041_a_scope_is_listed_for_its_owner_alone() {
    let node = common::node().await;
    let store = node.handle();
    let (alice, bob) = (common::scope("alice"), common::scope("bob"));
    remember(&node, &common::memory(&bob, "bob's", NOW)).await;
    Captures::configure(&store, &bob, on(30), &alice.owner, at(NOW))
        .await
        .unwrap();
    assert_eq!(capture(&node, &bob, "a query", NOW).await, Capture::Kept);
    let states = async |scope: &Scope, limit| {
        Captures::states_of_owner(&store, &scope.owner, at(NOW), limit)
            .await
            .unwrap()
    };
    assert_eq!(states(&alice, 10).await, Vec::new());
    let listed = states(&bob, 10).await;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].scope_id, ScopeId::of(&bob).as_str());
    assert!(listed[0].enabled && listed[0].named.is_some());
    assert_eq!(listed[0].held, 1);
    // Nothing was written to this one, so her decision speaks for it.
    configure(&node, &alice, on(30)).await;
    let listed = states(&alice, 10).await;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].named, None);
    assert_eq!(states(&bob, 0).await, Vec::new());
}

/// B-11, 041 FR-008: a row is read until its window ends and is then removed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr008_a_row_goes_when_its_window_ends() {
    let node = common::node().await;
    let (alice, bob) = (common::scope("alice"), common::scope("bob"));
    configure(&node, &alice, on(1)).await;
    configure(&node, &bob, on(2)).await;
    for scope in [&alice, &bob] {
        capture(&node, scope, "a query", NOW).await;
    }
    let ends = NOW + DAY;
    let store = node.handle();
    assert_eq!(queries(&node, &alice, ends - 1).await.len(), 1);
    assert!(queries(&node, &alice, ends).await.is_empty());
    assert_eq!(Captures::purge(&store, at(ends - 1)).await.unwrap(), 0);
    assert_eq!(Captures::purge(&store, at(ends)).await.unwrap(), 1);
    assert_eq!(queries(&node, &bob, ends).await.len(), 1);
    assert_eq!(held(&node).await, 1);
    node.shutdown().await;
}

/// D-28: a shorter window reaches the rows already kept, a longer one does not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d28_a_shorter_window_applies_to_what_is_kept() {
    let node = common::node().await;
    let (alice, bob) = (common::scope("alice"), common::scope("bob"));
    for scope in [&alice, &bob] {
        configure(&node, scope, on(10)).await;
        capture(&node, scope, "a query", NOW).await;
    }
    configure(&node, &alice, on(20)).await;
    assert!(queries(&node, &alice, NOW + 10 * DAY).await.is_empty());
    assert_eq!(queries(&node, &alice, NOW + 5 * DAY).await.len(), 1);
    configure(&node, &alice, on(3)).await;
    assert!(queries(&node, &alice, NOW + 3 * DAY).await.is_empty());
    assert_eq!(queries(&node, &alice, NOW + 3 * DAY - 1).await.len(), 1);
    assert_eq!(queries(&node, &bob, NOW + 10 * DAY - 1).await.len(), 1);
    node.shutdown().await;
}

/// B-11: the window has bounds, and a working scope has no queries.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b11_a_setting_that_makes_no_sense_is_refused() {
    let node = common::node().await;
    let alice = common::scope("alice");
    let working = Scope::working(common::sub("alice"), WorkKey::new("release 7").unwrap());
    for (scope, days) in [
        (&alice, 0),
        (&alice, MAX_RETENTION_DAYS + 1),
        (&working, 30),
    ] {
        let refused =
            Captures::configure(&node.handle(), scope, on(days), &scope.owner, at(NOW)).await;
        assert!(matches!(refused, Err(Error::Validation(_))), "{refused:?}");
        let setting = Captures::setting(&node.handle(), scope).await.unwrap();
        assert!(!setting.enabled);
    }
    configure(&node, &alice, on(MAX_RETENTION_DAYS)).await;
    node.shutdown().await;
}

/// D-28: the rows are read a page at a time, oldest first, also those of one
/// second, and the owner can remove them all without another scope's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d28_rows_are_paged_and_cleared() {
    let node = common::node().await;
    let (alice, bob) = (common::scope("alice"), common::scope("bob"));
    for scope in [&alice, &bob] {
        configure(&node, scope, on(1)).await;
    }
    capture(&node, &bob, "bob's", NOW).await;
    for (query, when) in [("a", NOW), ("b", NOW), ("c", NOW), ("d", NOW + 1)] {
        capture(&node, &alice, query, when).await;
    }
    let store = node.handle();
    let mut seen: Vec<String> = Vec::new();
    let mut after = None;
    loop {
        let page = Captures::page(&store, &alice, after.as_ref(), 2, at(NOW + 1))
            .await
            .unwrap();
        assert!(page.len() <= 2);
        seen.extend(page.iter().map(|row| row.query.clone()));
        let Some(last) = page.into_iter().next_back() else {
            break;
        };
        after = Some(last);
    }
    assert_eq!(seen.last().map(String::as_str), Some("d"));
    seen.sort_unstable();
    assert_eq!(seen, ["a", "b", "c", "d"]);

    assert_eq!(Captures::clear(&store, &alice).await.unwrap(), 4);
    assert!(queries(&node, &alice, NOW).await.is_empty());
    assert_eq!(queries(&node, &bob, NOW).await, ["bob's"]);
    assert!(
        Captures::setting(&store, &alice).await.unwrap().enabled,
        "clearing is not turning off"
    );
    node.shutdown().await;
}

async fn fill(node: &common::Node, scope: &Scope, rows: u32) {
    let sql = "INSERT INTO query_capture
            (scope_id, capture_id, query, filter, captured, expires)
        WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?2)
        SELECT ?1, 'filler ' || i, 'filler', '{}', ?3 + i, ?3 + i + 60 FROM n";
    let with = vec![
        Value::from(&ScopeId::of(scope)),
        Value::from(rows),
        Value::Integer(i64::try_from(NOW).unwrap()),
    ];
    let fill = vec![Statement::with_params(sql, with)];
    node.handle().txn(fill).await.unwrap();
}

/// D-28: a scope keeps so many rows, and one pass removes so many.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d28_rows_and_passes_are_bounded() {
    let node = common::node().await;
    let (alice, bob) = (common::scope("alice"), common::scope("bob"));
    configure(&node, &alice, on(1)).await;
    fill(&node, &alice, MAX_ROWS).await;
    fill(&node, &bob, 1).await;
    let later = NOW + u64::from(MAX_ROWS) + 1;
    assert_eq!(capture(&node, &alice, "newest", later).await, Capture::Kept);
    assert_eq!(held(&node).await, u64::from(MAX_ROWS) + 1);
    let first = "SELECT COUNT(*) AS count FROM query_capture WHERE capture_id = 'filler 1'";
    assert_eq!(common::count(&node, first, vec![]).await, 1, "only bob's");
    // Also when a clock went back, the new row is not the one that goes.
    assert_eq!(capture(&node, &alice, "late", NOW).await, Capture::Kept);
    let late = "SELECT COUNT(*) AS count FROM query_capture WHERE query = 'late'";
    assert_eq!(common::count(&node, late, vec![]).await, 1);
    assert_eq!(held(&node).await, u64::from(MAX_ROWS) + 1);
    let removed = Captures::purge(&node.handle(), at(later)).await.unwrap();
    assert_eq!(removed, u64::from(PURGE_ROWS));
    node.shutdown().await;
}

/// B-11, 014 B-7: erasing a memory removes it from the results of every query
/// that found it, and one that was erased meanwhile is not written.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b11_an_erased_memory_is_in_no_result() {
    let node = common::node().await;
    let alice = common::scope("alice");
    configure(&node, &alice, on(1)).await;
    let memories =
        ["the tea is green", "the coffee is black"].map(|text| common::memory(&alice, text, NOW));
    for memory in &memories {
        remember(&node, memory).await;
    }
    let [first, second] = memories.map(|memory| memory.id);
    found(&node, &alice, &[first, second], NOW).await;
    found(&node, &alice, &[second, first], NOW + 1).await;

    let rows = Captures::page(&node.handle(), &alice, None, 10, at(NOW + 1)).await;
    for row in rows.unwrap() {
        let ranks: Vec<u32> = row.results.iter().map(|r| r.rank).collect();
        assert_eq!(ranks, [1, 2]);
    }

    let authority = Authority::of(common::sub("alice"));
    let request = Erasure::new(&alice, first, &authority, at(NOW + 2));
    let store = node.handle();
    let erased = Eraser::new().erase(&store, &node.ledger, &request).await;
    erased.unwrap();
    found(&node, &alice, &[first, second], NOW + 3).await;

    let rows = Captures::page(&store, &alice, None, 10, at(NOW + 3))
        .await
        .unwrap();
    let left: Vec<Vec<(MemoryId, u32)>> = rows
        .iter()
        .map(|row| row.results.iter().map(|r| (r.memory_id, r.rank)).collect())
        .collect();
    assert_eq!(left, [[(second, 2)], [(second, 1)], [(second, 2)]]);
    node.shutdown().await;
}

/// B-11: the results of a row go with it, whichever way it goes, and those of
/// another row stay.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b11_a_rows_results_go_with_it() {
    let node = common::node().await;
    let (alice, bob) = (common::scope("alice"), common::scope("bob"));
    let store = node.handle();
    let mut ids = Vec::new();
    for scope in [&alice, &bob] {
        configure(&node, scope, on(1)).await;
        let memory = common::memory(scope, "the tea is green", NOW);
        remember(&node, &memory).await;
        ids.push(memory.id);
    }
    // A query that is not kept leaves no result either.
    let carol = common::scope("carol");
    let memory = common::memory(&carol, "the tea is green", NOW);
    remember(&node, &memory).await;
    let results = [CapturedResult {
        memory_id: memory.id,
        rank: 1,
        score: 0.5,
    }];
    let none = json!({});
    let kept = Captures::capture(&store, &carol, "a query", &none, &results, &[], at(NOW)).await;
    assert_eq!(kept.unwrap(), Capture::Off);
    assert_eq!(results_held(&node).await, 0);
    // Another scope's memory is none of this scope's results.
    found(&node, &alice, &[ids[0], ids[1]], NOW).await;
    found(&node, &bob, &[ids[1]], NOW + 9).await;
    assert_eq!(results_held(&node).await, 2);
    assert_eq!(Captures::purge(&store, at(NOW + DAY)).await.unwrap(), 1);
    assert_eq!(results_held(&node).await, 1);

    found(&node, &alice, &[ids[0]], NOW).await;
    fill(&node, &alice, MAX_ROWS).await;
    capture(&node, &alice, "newest", NOW + DAY).await;
    assert_eq!(results_held(&node).await, 1, "the oldest row went");

    found(&node, &alice, &[ids[0]], NOW + DAY).await;
    assert_eq!(results_held(&node).await, 2);
    Captures::clear(&store, &alice).await.unwrap();
    assert_eq!(results_held(&node).await, 1);
    node.shutdown().await;
}

/// FR-008, 014 B-9: erasing a scope removes its rows and its setting, also a
/// second time, when all it had since was a setting.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr008_erasing_a_scope_removes_its_captured_queries() {
    let node = common::node().await;
    let (alice, bob) = (common::scope("alice"), common::scope("bob"));
    for scope in [&alice, &bob] {
        configure(&node, scope, on(1)).await;
        capture(&node, scope, "a query", NOW).await;
    }
    let erase = async |when: u64| {
        Eraser::new()
            .erase_scope(
                &node.handle(),
                &node.ledger,
                &alice,
                &Authority::of(common::sub("alice")),
                100,
                at(when),
            )
            .await
            .unwrap();
        let setting = Captures::setting(&node.handle(), &alice).await.unwrap();
        assert_eq!(setting, CaptureSetting::default());
    };
    erase(NOW + 1).await;
    assert_eq!(held(&node).await, 1);
    assert_eq!(queries(&node, &bob, NOW).await, ["a query"]);
    assert_eq!(capture(&node, &alice, "late", NOW + 1).await, Capture::Off);

    configure(&node, &alice, on(1)).await;
    erase(NOW + 2).await;
    node.shutdown().await;
}
