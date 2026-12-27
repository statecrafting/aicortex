//! The gate's judgements as the routes count them (spec 043 B-5).
//!
//! The count is the process's, so this file has one test.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use aicortex_api::{Channel, Search, verdicts};
use common::{Cell, Who, capture_body};
use reqwest::{Method, header};
use serde_json::{Value, json};

async fn call(cell: &Cell, method: Method, path: &str, who: &Who, body: Value) -> Value {
    let request = cell
        .request(method, &format!("/api/v1{path}"), Some(who))
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.to_string());
    let text = request.send().await.unwrap().text().await.unwrap();
    serde_json::from_str(&text).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b5_each_judgement_is_counted_once_and_each_channel_is_timed() {
    let ran = Arc::new(Mutex::new(Vec::new()));
    let hook = Arc::clone(&ran);
    let search = Search::default().with_channel_hook(Arc::new(move |channel, _| {
        hook.lock().unwrap().push(channel);
    }));
    let cell = common::boot_with_search(search).await;
    let all = [
        "memory.read",
        "memory.write",
        "coordination.read",
        "coordination.write",
    ];
    let alice = Who::person("sub-alice", &all);
    assert_eq!(verdicts::counts(), BTreeMap::new());

    let answer = call(
        &cell,
        Method::POST,
        "/capture",
        &alice,
        capture_body("the kite is red"),
    )
    .await;
    let id = answer["results"][0]["id"].as_str().unwrap().to_owned();
    let admitted = |count| BTreeMap::from([(("admit", "none"), count)]);
    assert_eq!(verdicts::counts(), admitted(1));

    // The same text again is judged again, though it adds no memory.
    call(
        &cell,
        Method::POST,
        "/capture",
        &alice,
        capture_body("the kite is red"),
    )
    .await;
    assert_eq!(verdicts::counts(), admitted(2));

    let correction = json!({ "correction": { "text": "the kite is blue" } });
    let path = format!("/memories/{id}");
    call(&cell, Method::PATCH, &path, &alice, correction).await;
    assert_eq!(verdicts::counts(), admitted(3));

    let note = json!({ "work": "w", "text": "the kite is mine today" });
    let posted = call(&cell, Method::POST, "/working", &alice, note).await;
    assert!(posted["id"].is_string(), "{posted}");
    assert_eq!(verdicts::counts(), admitted(4));

    // A refusal counts under its reason, on both paths that refuse.
    let blank = "\u{200b}";
    call(&cell, Method::POST, "/capture", &alice, capture_body(blank)).await;
    let note = json!({ "work": "w", "text": blank });
    call(&cell, Method::POST, "/working", &alice, note).await;
    let mut expected = admitted(4);
    expected.insert(("refuse", "empty_after_normalization"), 2);
    assert_eq!(verdicts::counts(), expected);

    // This search has no query embedder, so the vector channel is skipped, and
    // a channel that did nothing has no time.
    let query = json!({ "query": "kite" });
    let found = call(&cell, Method::POST, "/search", &alice, query).await;
    assert!(found["trace"].is_object(), "{found}");
    assert_eq!(
        *ran.lock().unwrap(),
        [Channel::Text, Channel::Recency, Channel::Graph]
    );
    assert_eq!(verdicts::counts(), expected);
    cell.shutdown().await;
}
