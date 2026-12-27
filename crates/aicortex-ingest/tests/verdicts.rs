//! The gate's judgements as the sources count them (spec 043 B-5).
//!
//! The count is the process's, so this file has one test.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

#[path = "../../aicortex-api/tests/common/mod.rs"]
mod common;
#[path = "common/mod.rs"]
mod fixture;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use aicortex_api::verdicts;
use aicortex_ingest::portable::{import_route, route};
use aicortex_ingest::sources::decision_feed;
use aicortex_ingest::upload::{self, Staging};
use aicortex_ingest::webhook::Webhooks;
use aicortex_ingest::{IngestPolicy, SourceKind};
use common::{Cell, Who};
use fixture::{Stub, runner};
use rahi_kernel::Secrets;
use reqwest::Method;
use serde_json::{Value, json};

async fn send(cell: &Cell, method: Method, path: &str, body: Vec<u8>) -> Vec<u8> {
    let alice = Who::person("alice", &["memory.read", "memory.write", "memory.delete"]);
    let request = cell
        .request(method, &format!("/api/v1{path}"), Some(&alice))
        .header("content-type", "application/json")
        .body(body);
    let answer = request.send().await.unwrap();
    let status = answer.status();
    let body = answer.bytes().await.unwrap().to_vec();
    assert!(
        status.is_success(),
        "{path}: {status} {}",
        String::from_utf8_lossy(&body)
    );
    body
}

async fn post(cell: &Cell, path: &str, body: Value) -> Value {
    let answer = send(cell, Method::POST, path, body.to_string().into_bytes()).await;
    serde_json::from_slice(&answer).unwrap()
}

/// Run the source and wait for its end.
async fn run(cell: &Cell, options: Value) -> Value {
    let started = post(cell, "/sources/notes/runs", options).await;
    let path = format!(
        "/sources/notes/runs/{}",
        started["run_id"].as_str().unwrap()
    );
    for _ in 0..300 {
        let report = send(cell, Method::GET, &path, Vec::new()).await;
        let report: Value = serde_json::from_slice(&report).unwrap();
        if report["state"] != "running" {
            assert_eq!(report["state"], "completed", "{report}");
            return report;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the run did not end");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b5_every_source_counts_what_it_offers_and_a_dry_run_does_not() {
    let stub = Stub::new("notes", SourceKind::Authenticated, fixture::fixture(5));
    let files = tempfile::tempdir().unwrap();
    let staging = Arc::new(Staging::new(files.path()));
    let mut routes = aicortex_ingest::routes::routes(runner(
        std::slice::from_ref(&stub),
        IngestPolicy::default(),
    ));
    routes.extend(import_route::routes(Arc::clone(&staging), 1));
    routes.extend(upload::routes(staging));
    routes.extend(route::routes());
    routes.extend(decision_feed::routes());
    routes.extend(Webhooks::new(Secrets::new(Arc::new(|_: &str| None))).routes());
    let cell = common::boot_routed(routes).await;

    let report = run(&cell, json!({ "dry_run": true })).await;
    assert_eq!(report["counts"]["admitted"], 5);
    assert_eq!(verdicts::counts(), BTreeMap::new());

    run(&cell, json!({})).await;
    let mut expected = BTreeMap::from([(("admit", "none"), 5)]);
    assert_eq!(verdicts::counts(), expected);

    let archive = send(&cell, Method::POST, "/scopes/personal/export", Vec::new()).await;

    // The decision feed.
    let events = include_str!("../testdata/sessions/events.json");
    let events: Value = serde_json::from_str(events).unwrap();
    post(&cell, "/ingest/sessions", events[0]["event"].clone()).await;
    expected.insert(("admit", "none"), 6);
    assert_eq!(verdicts::counts(), expected);

    // A webhook: a clip is someone else's text, so it waits for a person.
    let clip = json!({ "selection": "a passage", "url": "https://example.org/a",
        "title": "A page", "captured_at": 1_900_000_000 });
    let kept = post(&cell, "/clips", clip).await;
    assert_eq!(kept["state"], "quarantined");
    expected.insert(("quarantine", "origin_unestablished"), 1);
    assert_eq!(verdicts::counts(), expected);

    // An import judges each memory of the archive.
    let staged = send(
        &cell,
        Method::POST,
        "/uploads?scope=project&project=kite",
        archive,
    )
    .await;
    let staged: Value = serde_json::from_slice(&staged).unwrap();
    let mut events = cell.events.subscribe();
    let upload = json!({ "upload_id": staged["upload_id"] });
    post(&cell, "/scopes/project:kite/import", upload).await;
    loop {
        let event = tokio::time::timeout(Duration::from_secs(30), events.recv());
        let event = event.await.expect("the import ends").unwrap();
        if event.name == import_route::EVENT_IMPORT && event.data.state != "running" {
            assert_eq!(event.data.state, "completed");
            break;
        }
    }
    expected.insert(("admit", "none"), 11);
    assert_eq!(verdicts::counts(), expected);
    cell.shutdown().await;
}
