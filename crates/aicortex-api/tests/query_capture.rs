//! Capture of a scope's queries over HTTP (spec 040 B-11, FR-008; 041 B-11).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use std::sync::{Arc, Mutex};

use aicortex_api::{CaptureOutcome, QueryCapture, Search};
use aicortex_store::query_capture::CapturedQuery;
use aicortex_store::{QueryCaptureRepo, ScrubPattern};
use aicortex_types::Scope;
use common::{Cell, Who};
use rahi_types::{Sub, UnixSeconds};
use reqwest::{Method, StatusCode, header};
use serde_json::{Value, json};

const PATH: &str = "/query-capture";
const ALL: &[&str] = &[
    "memory.read",
    "memory.write",
    "memory.delete",
    "memory.admin",
];

async fn call(
    cell: &Cell,
    method: Method,
    path: &str,
    who: &Who,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut request = cell.request(method, &format!("/api/v1{path}"), Some(who));
    if let Some(body) = body {
        request = request
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.to_string());
    }
    let response = request.send().await.expect("answered");
    let status = response.status();
    let bytes = response.bytes().await.expect("a body");
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn search(cell: &Cell, who: &Who, query: &str) -> Value {
    let body = json!({ "query": query, "filter": { "kinds": ["fact"] } });
    let (status, found) = call(cell, Method::POST, "/search", who, Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{found}");
    found
}

async fn turn(cell: &Cell, who: &Who, enabled: bool) {
    let body = json!({ "enabled": enabled });
    let (status, view) = call(cell, Method::PUT, PATH, who, Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["enabled"], enabled);
    assert_eq!(view["retention_days"], 30);
}

async fn kept(cell: &Cell, sub: &str) -> Vec<CapturedQuery> {
    let scope = Scope::personal(Sub::new(sub));
    QueryCaptureRepo::page(&cell.store.handle(), &scope, None, 100, UnixSeconds::new(1))
        .await
        .unwrap()
}

/// Boot a cell that notes what its capture hook was told.
async fn boot(patterns: &[&str]) -> (Cell, Arc<Mutex<Vec<CaptureOutcome>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let noted = Arc::clone(&seen);
    let patterns = patterns.iter().map(|p| ScrubPattern::parse(p).unwrap());
    let capture = QueryCapture::new(patterns.collect())
        .with_hook(Arc::new(move |outcome| noted.lock().unwrap().push(outcome)));
    let cell = common::boot_with_search(Search::default().with_query_capture(capture)).await;
    (cell, seen)
}

/// FR-008: with capture off a search writes no row. With it on, a row holds the
/// scrubbed query, the filter and what was found, and no text of a memory. A
/// query with a credential leaves none. Only the owner's scope is concerned.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr008_a_search_is_captured_once_its_owner_says_so() {
    let (cell, seen) = boot(&["BK-#+"]).await;
    let (alice, bob) = (Who::person("sub-alice", ALL), Who::person("sub-bob", ALL));
    let fact = json!({ "candidates": [
        { "kind": "fact", "text": "the marmalade recipe is vellichor" }
    ] });
    let (status, _) = call(&cell, Method::POST, "/capture", &alice, Some(fact)).await;
    assert!(status.is_success());

    search(&cell, &alice, "marmalade").await;
    let (status, view) = call(&cell, Method::GET, PATH, &alice, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        view,
        json!({ "enabled": false, "retention_days": 30, "held": 0 })
    );
    assert!(seen.lock().unwrap().is_empty(), "off is no outcome");

    turn(&cell, &alice, true).await;
    let found = search(&cell, &alice, "marmalade for ann@example.com, BK-20391").await;
    let secret = ["ghp", "_", &"x".repeat(36)].concat();
    search(&cell, &alice, &format!("marmalade {secret}")).await;
    search(&cell, &bob, "marmalade").await;

    let rows = kept(&cell, "sub-alice").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].query, "marmalade for [email], [removed]");
    assert_eq!(rows[0].filter["kinds"], json!(["fact"]));
    let hits = found["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1, "{found}");
    assert_eq!(rows[0].results.len(), 1);
    assert_eq!(json!(rows[0].results[0].memory_id), hits[0]["id"]);
    assert_eq!(json!(rows[0].results[0].rank), hits[0]["rank"]);
    assert_eq!(json!(rows[0].results[0].score), hits[0]["score"]);
    assert!(!serde_json::to_string(&rows).unwrap().contains("vellichor"));
    assert_eq!(cell.rows("query_capture").await, 1);
    assert_eq!(
        *seen.lock().unwrap(),
        [CaptureOutcome::Kept, CaptureOutcome::Credential]
    );

    turn(&cell, &alice, false).await;
    search(&cell, &alice, "marmalade again").await;
    let (_, view) = call(&cell, Method::GET, PATH, &alice, None).await;
    assert_eq!(view["held"], 1, "turning it off removes nothing: {view}");
    let (status, cleared) = call(&cell, Method::DELETE, PATH, &bob, None).await;
    assert_eq!((status, cleared), (StatusCode::OK, json!({ "removed": 0 })));
    let (status, cleared) = call(&cell, Method::DELETE, PATH, &alice, None).await;
    assert_eq!((status, cleared), (StatusCode::OK, json!({ "removed": 1 })));
    assert_eq!(cell.rows("query_capture").await, 0);
    cell.shutdown().await;
}

/// B-11: a capture that fails is counted, and the search is answered as ever.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b11_a_failed_capture_does_not_fail_the_search() {
    let (cell, seen) = boot(&[]).await;
    let alice = Who::person("sub-alice", ALL);
    turn(&cell, &alice, true).await;
    let before = search(&cell, &alice, "marmalade").await;
    let broken = rahi_store::Statement::with_params("DROP TABLE query_capture", vec![]);
    cell.store.handle().txn(vec![broken]).await.unwrap();
    let after = search(&cell, &alice, "marmalade").await;
    assert_eq!(before["hits"], after["hits"]);
    assert_eq!(
        *seen.lock().unwrap(),
        [CaptureOutcome::Kept, CaptureOutcome::Failed]
    );
    cell.shutdown().await;
}

/// D-29: a project's scope is decided apart from the personal one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d29_each_scope_is_decided_for_itself() {
    let (cell, _) = boot(&[]).await;
    let alice = Who::person("sub-alice", ALL);
    let project = "/query-capture?scope=project&project=atlas";
    let body = json!({ "enabled": true, "retention_days": 7 });
    let (status, view) = call(&cell, Method::PUT, project, &alice, Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(
        view,
        json!({ "enabled": true, "retention_days": 7, "held": 0 })
    );
    search(&cell, &alice, "marmalade").await;
    let (_, view) = call(&cell, Method::GET, PATH, &alice, None).await;
    assert_eq!(
        view,
        json!({ "enabled": false, "retention_days": 30, "held": 0 })
    );
    let body = json!({ "query": "tea", "scope": { "kind": "project", "project": "atlas" } });
    let (status, _) = call(&cell, Method::POST, "/search", &alice, Some(body)).await;
    assert_eq!(status, StatusCode::OK);
    let (_, view) = call(&cell, Method::GET, project, &alice, None).await;
    assert_eq!(view["held"], 1);
    cell.shutdown().await;
}

/// D-29: only a person decides, each act needs its own permission, and nobody
/// decides for another person's scope.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d29_only_the_owner_in_person_decides() {
    let (cell, _) = boot(&[]).await;
    let on = || Some(json!({ "enabled": true }));
    let service = Who::service("importer", ALL);
    for (method, body) in [
        (Method::GET, None),
        (Method::PUT, on()),
        (Method::DELETE, None),
    ] {
        let (status, _) = call(&cell, method.clone(), PATH, &service, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} by a service");
    }
    for (method, body, scope) in [
        (Method::GET, None, "memory.read"),
        (Method::PUT, on(), "memory.admin"),
        (Method::DELETE, None, "memory.delete"),
    ] {
        let others: Vec<&'static str> = ALL.iter().copied().filter(|s| *s != scope).collect();
        let without = Who::person("sub-alice", &others);
        let (status, _) = call(&cell, method.clone(), PATH, &without, body.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} without {scope}");
        let with = Who::person("sub-alice", &[scope]);
        let (status, _) = call(&cell, method.clone(), PATH, &with, body.clone()).await;
        assert_eq!(status, StatusCode::OK, "{method} with {scope}");
        let bob = Who::person("sub-bob", ALL);
        let hers = "/query-capture?owner=sub-alice";
        let (status, _) = call(&cell, method.clone(), hers, &bob, body).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} by somebody else");
    }
    let alice = Who::person("sub-alice", ALL);
    for body in [
        json!({}),
        json!({ "enabled": true, "retention_days": 0 }),
        json!({ "enabled": true, "retention_days": 367 }),
        json!({ "enabled": true, "scrub": false }),
    ] {
        let (status, answer) = call(&cell, Method::PUT, PATH, &alice, Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    }
    cell.shutdown().await;
}
