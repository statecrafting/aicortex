//! The import over a socket (spec 042 B-4, B-5, D-43).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

#[path = "../../aicortex-api/tests/common/mod.rs"]
mod common;

use std::sync::Arc;
use std::time::Duration;

use aicortex_api::events::{ApiEvent, EventData};
use aicortex_ingest::portable::import_route::{EVENT_IMPORT, routes};
use aicortex_ingest::portable::route;
use aicortex_ingest::upload::{self, Staging, UploadId};
use aicortex_types::Scope;
use common::{Cell, Who, capture_body};
use rahi_store::Statement;
use rahi_types::Sub;
use reqwest::{Method, StatusCode};
use serde_json::{Value as Json, json};
use tokio::sync::broadcast::Receiver;

const EXPORT: &str = "/api/v1/scopes/personal/export";
const IMPORT: &str = "/api/v1/scopes/personal/import";
const APOLLO: &str = "/api/v1/scopes/project:apollo/import";

struct Served {
    cell: Cell,
    staging: Arc<Staging>,
    _files: tempfile::TempDir,
}

async fn served() -> Served {
    let files = tempfile::tempdir().unwrap();
    let staging = Arc::new(Staging::new(files.path()));
    let mut all = routes(Arc::clone(&staging), 2);
    all.extend(upload::routes(Arc::clone(&staging)));
    all.extend(route::routes());
    Served {
        cell: common::boot_routed(all).await,
        staging,
        _files: files,
    }
}

fn who(sub: &str) -> Who {
    Who::person(sub, &["memory.read", "memory.write", "memory.delete"])
}

impl Served {
    async fn send(
        &self,
        method: Method,
        path: &str,
        who: Option<&Who>,
        body: impl Into<reqwest::Body>,
    ) -> (StatusCode, Vec<u8>) {
        let request = self.cell.request(method, path, who).body(body);
        let response = request.send().await.expect("answered");
        (response.status(), response.bytes().await.unwrap().to_vec())
    }

    async fn json(
        &self,
        method: Method,
        path: &str,
        who: Option<&Who>,
        body: Option<Json>,
    ) -> (StatusCode, Json) {
        let mut request = self.cell.request(method, path, who);
        if let Some(body) = body {
            request = request
                .header("content-type", "application/json")
                .body(body.to_string());
        }
        let response = request.send().await.expect("answered");
        let status = response.status();
        let text = response.text().await.unwrap();
        (status, serde_json::from_str(&text).unwrap_or(Json::Null))
    }

    async fn capture(&self, who: &Who, text: &str) {
        let body = Some(capture_body(text));
        let (status, answer) = self
            .json(Method::POST, "/api/v1/capture", Some(who), body)
            .await;
        assert!(status.is_success(), "{answer}");
    }

    async fn stage(&self, who: &Who, query: &str, bytes: Vec<u8>) -> String {
        let path = format!("/api/v1/uploads{query}");
        let (status, answer) = self.send(Method::POST, &path, Some(who), bytes).await;
        assert_eq!(status, StatusCode::CREATED);
        let answer: Json = serde_json::from_slice(&answer).unwrap();
        answer["upload_id"].as_str().unwrap().to_owned()
    }

    async fn start(&self, path: &str, who: Option<&Who>, upload: &str) -> (StatusCode, Json) {
        let body = Some(json!({"upload_id": upload}));
        self.json(Method::POST, path, who, body).await
    }
}

/// What the imports said on the event bus, until one ended.
async fn ended(events: &mut Receiver<ApiEvent>) -> Vec<EventData> {
    let mut said: Vec<EventData> = Vec::new();
    while said.last().is_none_or(|event| event.state == "running") {
        let event = tokio::time::timeout(Duration::from_secs(30), events.recv());
        let event = event.await.expect("the import ends").unwrap();
        if event.name == EVENT_IMPORT {
            said.push(event.data);
        }
    }
    said
}

/// B-4: what one scope exports, another imports, and the report says how it
/// went. The upload goes with the import that read it to its end.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b4_a_staged_archive_becomes_memories_of_the_scope() {
    let served = served().await;
    let (alice, bob) = (who("sub-alice"), who("sub-bob"));
    served.capture(&alice, "Alice keeps a red kite.").await;
    let (_, bytes) = served.send(Method::POST, EXPORT, Some(&alice), "").await;
    let project = "?scope=project&project=apollo";
    let upload = served.stage(&bob, project, bytes).await;

    // A file belongs to the scope it was staged for, and to its owner.
    let (status, _) = served.start(IMPORT, Some(&bob), &upload).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = served.start(APOLLO, Some(&alice), &upload).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let mut events = served.cell.events.subscribe();
    let (status, started) = served.start(APOLLO, Some(&bob), &upload).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");
    assert_eq!(
        (&started["state"], &started["left_out"]),
        (&json!("running"), &json!({}))
    );
    let archive = started["archive"].as_str().unwrap();
    let said = ended(&mut events).await;
    let states: Vec<&str> = said.iter().map(|event| event.state.as_str()).collect();
    assert_eq!(states, ["running", "completed"]);
    for event in &said {
        assert_eq!(event.id.as_deref(), Some(archive));
        assert_eq!(event.scope, "project/apollo");
    }

    let reader = Who::person("sub-bob", &["memory.read"]);
    let path = format!("{APOLLO}/{archive}");
    let (status, report) = served.json(Method::GET, &path, Some(&reader), None).await;
    assert_eq!(status, StatusCode::OK);
    let expected = json!({"archive": archive, "state": "completed", "stored": 1, "merged": 0,
        "notes": {}});
    assert_eq!(report, expected);
    let listed = "/api/v1/memories?scope=project&project=apollo";
    let (_, found) = served.json(Method::GET, listed, Some(&bob), None).await;
    assert!(found.to_string().contains("red kite"), "{found}");

    // The import is of this scope alone, and its file is gone.
    for (path, who) in [(format!("{IMPORT}/{archive}"), &bob), (path, &alice)] {
        let (status, _) = served.json(Method::GET, &path, Some(who), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
    let (status, _) = served.start(APOLLO, Some(&bob), &upload).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    served.cell.shutdown().await;
}

/// D-43: an import needs the permission to write and the one to delete.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d43_an_import_needs_both_permissions_and_a_whole_archive() {
    let served = served().await;
    let alice = who("sub-alice");
    let (_, bytes) = served.send(Method::POST, EXPORT, Some(&alice), "").await;
    let upload = served.stage(&alice, "", bytes.clone()).await;
    for held in [
        &["memory.read", "memory.write"][..],
        &["memory.read", "memory.delete"],
        &["memory.admin"],
    ] {
        let lacking = Who::person("sub-alice", held);
        let (status, _) = served.start(IMPORT, Some(&lacking), &upload).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{held:?}");
    }
    let (status, _) = served.start(IMPORT, None, &upload).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    for body in [json!({}), json!({"upload_id": upload, "force": true})] {
        let (status, _) = served
            .json(Method::POST, IMPORT, Some(&alice), Some(body))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    let large = json!({"upload_id": " ".repeat(2000)});
    let (status, _) = served
        .json(Method::POST, IMPORT, Some(&alice), Some(large))
        .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    let (status, _) = served.start(IMPORT, Some(&alice), "../secrets").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // A cut archive is refused before anything of it is used, and a refusal
    // holds up no later import.
    let cut = served.stage(&alice, "", bytes[..700].to_vec()).await;
    for _ in 0..2 {
        let (status, answer) = served.start(IMPORT, Some(&alice), &cut).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
        assert_eq!(answer["code"], "archive_refused");
    }
    let mut events = served.cell.events.subscribe();
    let writer = Who::person("sub-alice", &["memory.write", "memory.delete"]);
    let (status, _) = served.start(IMPORT, Some(&writer), &upload).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(ended(&mut events).await.last().unwrap().state, "completed");
    served.cell.shutdown().await;
}

/// D-43: one import of a subject at a time, and one that stops keeps its upload
/// and goes on when it is asked for again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d43_an_import_that_stops_goes_on_when_asked_again() {
    let served = served().await;
    let (alice, bob) = (who("sub-alice"), who("sub-bob"));
    for n in 0..3 {
        served
            .capture(&alice, &format!("Kite number {n} is red."))
            .await;
    }
    let (_, bytes) = served.send(Method::POST, EXPORT, Some(&alice), "").await;
    let upload = served.stage(&bob, "", bytes).await;
    let store = served.cell.store.handle();
    let sql = |text: &str| vec![Statement::with_params(text.to_owned(), vec![])];
    // It can begin and store its memories, and then not finish.
    let block = "CREATE TRIGGER stop BEFORE UPDATE OF phase ON import_run WHEN NEW.phase = 2
        BEGIN SELECT RAISE(ABORT, 'stopped'); END";
    store.txn(sql(block)).await.unwrap();

    let mut events = served.cell.events.subscribe();
    let (first, second) = tokio::join!(
        served.start(IMPORT, Some(&bob), &upload),
        served.start(IMPORT, Some(&bob), &upload)
    );
    let mut statuses = [first.0, second.0];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::ACCEPTED, StatusCode::CONFLICT]);
    let started = if first.0 == StatusCode::ACCEPTED {
        first.1
    } else {
        second.1
    };
    let failed = ended(&mut events).await.pop().unwrap();
    assert_eq!(failed.state, "failed");
    assert_eq!(failed.reason_code.as_deref(), Some("conflict"));

    let path = format!("{IMPORT}/{}", started["archive"].as_str().unwrap());
    let (_, report) = served.json(Method::GET, &path, Some(&bob), None).await;
    assert_eq!(
        (&report["state"], &report["stored"]),
        (&json!("stopped"), &json!(3))
    );
    let owned = Scope::personal(Sub::new("sub-bob"));
    let id = UploadId::parse(&upload).unwrap();
    assert!(served.staging.read(&owned, &id).is_ok());

    store.txn(sql("DROP TRIGGER stop")).await.unwrap();
    let (status, _) = served.start(IMPORT, Some(&bob), &upload).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(ended(&mut events).await.last().unwrap().state, "completed");
    let (_, report) = served.json(Method::GET, &path, Some(&bob), None).await;
    assert_eq!(
        (&report["state"], &report["stored"]),
        (&json!("completed"), &json!(3))
    );
    assert!(served.staging.read(&owned, &id).is_err());
    served.cell.shutdown().await;
}
