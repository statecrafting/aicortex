//! The export over a socket (spec 042 B-3, B-9, FR-006, D-38).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

#[path = "../../aicortex-api/tests/common/mod.rs"]
mod common;

use std::collections::BTreeSet;
use std::io::Cursor;
use std::sync::Arc;
use std::time::Duration;

use aicortex_ingest::portable::read::verify;
use aicortex_ingest::portable::route::{
    EVENT_EXPORT, EXPORT_ID, MAX_PER_SUBJECT, Stalled, routes_with,
};
use aicortex_store::ScopeId;
use aicortex_types::Scope;
use common::{Cell, Who, capture_body};
use rahi_store::{Statement, Value};
use rahi_types::Sub;
use reqwest::{Method, Response, StatusCode, header};
use serde_json::{Value as Json, json};
use tokio::sync::watch;

const PERSONAL: &str = "/api/v1/scopes/personal/export";

fn who(sub: &str) -> Who {
    Who::person(sub, &["memory.read", "memory.write", "memory.delete"])
}

/// A cell, and the word that whoever takes nothing has waited long enough.
/// The test gives it, so that no answer here depends on how fast it runs.
async fn cell() -> (Cell, watch::Sender<bool>) {
    let (given, word) = watch::channel(false);
    let stalled: Stalled = Arc::new(move || {
        let mut word = word.clone();
        Box::pin(async move {
            if word.wait_for(|given| *given).await.is_err() {
                std::future::pending::<()>().await;
            }
        })
    });
    (common::boot_routed(routes_with(stalled)).await, given)
}

async fn send(cell: &Cell, path: &str, who: Option<&Who>, body: Option<Json>) -> Response {
    let mut request = cell.request(Method::POST, path, who);
    if let Some(body) = body {
        request = request
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.to_string());
    }
    request.send().await.expect("answered")
}

/// Capture `text` and return its id.
async fn capture(cell: &Cell, who: &Who, text: &str, scope: Option<Json>) -> String {
    let mut body = capture_body(text);
    if let Some(scope) = scope {
        body["scope"] = scope;
    }
    let response = send(cell, "/api/v1/capture", Some(who), Some(body)).await;
    let status = response.status();
    let answer: Json = serde_json::from_str(&response.text().await.unwrap()).unwrap();
    assert!(status.is_success(), "{answer}");
    let found = answer.pointer("/results/0/id").and_then(Json::as_str);
    found.unwrap_or_else(|| panic!("{answer}")).to_owned()
}

fn holds(bytes: &[u8], text: &str) -> bool {
    bytes
        .windows(text.len())
        .any(|part| part == text.as_bytes())
}

/// The states an export said on the event bus, until it ended.
async fn states(
    events: &mut tokio::sync::broadcast::Receiver<aicortex_api::events::ApiEvent>,
    id: &str,
) -> Vec<String> {
    let mut states = Vec::new();
    while states.last().is_none_or(|state| state == "running") {
        let event = tokio::time::timeout(Duration::from_secs(20), events.recv());
        let event = event.await.expect("the export ends").unwrap();
        if event.name == EVENT_EXPORT && event.data.id.as_deref() == Some(id) {
            states.push(event.data.state);
        }
    }
    states
}

fn id_of(response: &Response) -> String {
    response.headers()[EXPORT_ID.as_str()]
        .to_str()
        .unwrap()
        .to_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr006_an_export_streams_the_scope_the_path_names_and_no_other() {
    let (cell, _patient) = cell().await;
    let (alice, bob) = (who("sub-alice"), who("sub-bob"));
    let project = json!({"kind": "project", "project": "apollo"});
    let own = capture(&cell, &alice, "Alice keeps a red kite.", None).await;
    let inside = capture(&cell, &alice, "Apollo ships in May.", Some(project)).await;
    let other = capture(&cell, &bob, "Bob keeps a blue heron.", None).await;

    let mut events = cell.events.subscribe();
    // Reading is enough.
    let reader = Who::person("sub-alice", &["memory.read"]);
    let response = send(&cell, PERSONAL, Some(&reader), None).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "application/x-tar"
    );
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let id = id_of(&response);
    let bytes = response.bytes().await.unwrap();
    let archive = verify(Cursor::new(&bytes[..])).unwrap();
    assert_eq!(archive.manifest().scope.owner, "sub-alice");
    assert_eq!(archive.manifest().counts["memories"], 1);
    assert!(holds(&bytes, &own) && holds(&bytes, "red kite"));
    for foreign in [&inside, &other, "Apollo", "heron", "sub-bob"] {
        assert!(!holds(&bytes, foreign), "{foreign} crossed");
    }
    assert_eq!(states(&mut events, &id).await, ["running", "completed"]);

    let path = "/api/v1/scopes/project:apollo/export";
    let bytes = send(
        &cell,
        path,
        Some(&reader),
        Some(json!({"embeddings": true})),
    )
    .await;
    let bytes = bytes.bytes().await.unwrap();
    verify(Cursor::new(&bytes[..])).unwrap();
    assert!(holds(&bytes, &inside) && !holds(&bytes, &own));

    // The same path is the caller's own scope, for whoever asks.
    let bytes = send(&cell, path, Some(&bob), None).await;
    let bytes = bytes.bytes().await.unwrap();
    let archive = verify(Cursor::new(&bytes[..])).unwrap();
    assert_eq!(archive.manifest().counts["memories"], 0);
    assert!(!holds(&bytes, "Apollo ships"));
    cell.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b9_reading_the_scope_is_what_an_export_needs() {
    let (cell, _patient) = cell().await;
    let writer = Who::person("sub-alice", &["memory.write"]);
    let status = |response: Response| response.status();
    let response = send(&cell, PERSONAL, Some(&writer), None).await;
    assert_eq!(status(response), StatusCode::FORBIDDEN);
    let response = send(&cell, PERSONAL, None, None).await;
    assert_eq!(status(response), StatusCode::UNAUTHORIZED);
    let service = Who::service("backup", &["memory.read"]);
    let response = send(&cell, PERSONAL, Some(&service), None).await;
    assert_eq!(status(response), StatusCode::OK);

    let alice = who("sub-alice");
    for id in ["project", "project:", "personal:x", "shared", "team:x", "x"] {
        let path = format!("/api/v1/scopes/{id}/export");
        let response = send(&cell, &path, Some(&alice), None).await;
        assert_eq!(status(response), StatusCode::BAD_REQUEST, "{id}");
    }
    for body in [json!({"embedings": true}), json!([1, 2])] {
        let response = send(&cell, PERSONAL, Some(&alice), Some(body)).await;
        assert_eq!(status(response), StatusCode::BAD_REQUEST);
    }
    let large = json!({"embeddings": " ".repeat(2000)});
    let response = send(&cell, PERSONAL, Some(&alice), Some(large)).await;
    assert_eq!(status(response), StatusCode::PAYLOAD_TOO_LARGE);
    cell.shutdown().await;
}

/// B-3: vectors are in the archive when the request asks for them, and only then.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b3_the_request_says_whether_vectors_are_exported() {
    let (cell, _patient) = cell().await;
    let alice = who("sub-alice");
    let id = capture(&cell, &alice, "Alice keeps a red kite.", None).await;
    let scope = ScopeId::of(&Scope::personal(Sub::new("sub-alice")));
    let of = || vec![Value::from(&scope), Value::from(id.clone())];
    let statements = vec![
        Statement::with_params(
            "INSERT INTO chunk SELECT ?2, ?1, ?2, revision, 0, 0, 5 FROM embedding_model WHERE active = 1",
            of(),
        ),
        Statement::with_params(
            "INSERT INTO embedding SELECT ?1, ?2, model_id, revision, 0, dims, normalized,
                 zeroblob(4 * dims), 1 FROM embedding_model WHERE active = 1",
            of(),
        ),
    ];
    cell.store.handle().txn(statements).await.unwrap();
    for (body, asked) in [
        (None, false),
        (Some(json!({})), false),
        (Some(json!({"embeddings": false})), false),
        (Some(json!({"embeddings": true})), true),
    ] {
        let response = send(&cell, PERSONAL, Some(&alice), body.clone()).await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.bytes().await.unwrap();
        verify(Cursor::new(&bytes[..])).unwrap();
        assert_eq!(holds(&bytes, "embeddings/000001.f32"), asked, "{body:?}");
        assert_eq!(holds(&bytes, "test-local"), asked, "{body:?}");
    }
    cell.shutdown().await;
}

/// More than the sockets between a caller and the cell hold.
async fn fill(cell: &Cell, who: &Who) -> String {
    let text = "Kites and herons over the bay. ".repeat(1900);
    let mut last = String::new();
    for group in 0..15 {
        let candidates: Vec<Json> = (0..20)
            .map(|index| json!({"kind": "observation", "text": format!("{group} {index} {text}")}))
            .collect();
        let body = json!({ "candidates": candidates });
        let response = send(cell, "/api/v1/capture", Some(who), Some(body)).await;
        let answer: Json = serde_json::from_str(&response.text().await.unwrap()).unwrap();
        let found = answer.pointer("/results/0/id").and_then(Json::as_str);
        found
            .unwrap_or_else(|| panic!("{answer}"))
            .clone_into(&mut last);
    }
    last
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d38_an_export_ends_with_its_reader_and_a_failed_one_breaks_off() {
    let (cell, waited) = cell().await;
    let alice = who("sub-alice");
    let victim = fill(&cell, &alice).await;
    let mut events = cell.events.subscribe();

    // Past 16 MiB it says again that it is running.
    let response = send(&cell, PERSONAL, Some(&alice), None).await;
    let id = id_of(&response);
    let length = response.bytes().await.unwrap().len();
    assert!((16 << 20..32 << 20).contains(&length), "{length}");
    assert_eq!(
        states(&mut events, &id).await,
        ["running", "running", "completed"]
    );

    // One reader leaves, and one stops reading but stays.
    let response = send(&cell, PERSONAL, Some(&alice), None).await;
    let id = id_of(&response);
    drop(response);
    assert_eq!(states(&mut events, &id).await.last().unwrap(), "failed");
    let mut idle = Vec::new();
    for _ in 0..MAX_PER_SUBJECT {
        let response = send(&cell, PERSONAL, Some(&alice), None).await;
        assert_eq!(response.status(), StatusCode::OK);
        idle.push(response);
    }
    let refused = send(&cell, PERSONAL, Some(&alice), None).await;
    assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
    let other = send(&cell, PERSONAL, Some(&who("sub-bob")), None).await;
    assert_eq!(other.status(), StatusCode::OK);
    waited.send_replace(true);
    let mut under_way: BTreeSet<String> = idle.iter().map(id_of).collect();
    while !under_way.is_empty() {
        let event = tokio::time::timeout(Duration::from_secs(60), events.recv());
        let data = event.await.expect("the exports end").unwrap().data;
        if data.state == "failed" {
            under_way.remove(&data.id.unwrap());
        }
    }
    waited.send_replace(false);
    // However late the reader comes back, the download does not end cleanly.
    for stalled in idle {
        assert!(stalled.bytes().await.is_err(), "a cut archive reads whole");
    }

    // Something is erased while the archive is under way.
    let response = send(&cell, PERSONAL, Some(&alice), None).await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "the places are free again"
    );
    let id = id_of(&response);
    let path = format!("/api/v1/memories/{victim}");
    let erased = cell
        .request(Method::DELETE, &path, Some(&alice))
        .send()
        .await;
    assert!(erased.unwrap().status().is_success());
    assert!(
        response.bytes().await.is_err(),
        "a failed export reads whole"
    );
    assert_eq!(states(&mut events, &id).await.last().unwrap(), "failed");
    cell.shutdown().await;
}
