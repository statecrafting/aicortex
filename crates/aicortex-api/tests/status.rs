//! `GET /status` over HTTP, and the ceiling it reports (spec 041 B-7, B-11).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use aicortex_api::status::{CeilingHost, admits, ceiling, features};
use aicortex_api::{Feature, QueryCapture, Reach, Search};
use common::{Cell, Who};
use rahi_kernel::Manifest;
use reqwest::{Method, StatusCode, header};
use serde_json::{Value, json};

const ALL: &[&str] = &["memory.read", "memory.write", "memory.admin"];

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

async fn status(cell: &Cell, who: &Who) -> Value {
    let (status, view) = call(cell, Method::GET, "/status", who, None).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    view
}

/// B-7: the route needs `memory.read` and says what the app can reach.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b7_the_status_needs_memory_read_and_reports_the_reach() {
    let made = Arc::new(AtomicU64::new(0));
    let counted = Arc::clone(&made);
    let feature = Feature {
        name: "remote_embedding".to_owned(),
        hosts: vec!["models.example".to_owned()],
        service: None,
    };
    let reach = Reach::new(vec![feature], move || {
        BTreeMap::from([("models.example".to_owned(), counted.load(Ordering::SeqCst))])
    });
    let cell = common::boot_reaching(Search::default(), reach).await;
    let (refused, _) = call(
        &cell,
        Method::GET,
        "/status",
        &Who::person("sub-alice", &["memory.write", "memory.admin"]),
        None,
    )
    .await;
    assert_eq!(refused, StatusCode::FORBIDDEN);
    let nobody = cell.request(Method::GET, "/api/v1/status", None);
    let nobody = nobody.send().await.expect("answered").status();
    assert_eq!(nobody, StatusCode::UNAUTHORIZED);

    made.store(3, Ordering::SeqCst);
    let alice = Who::person("sub-alice", &["memory.read"]);
    let expected = json!({
        "egress": [],
        "features": [{
            "name": "remote_embedding",
            "hosts": [{ "host": "models.example", "in_ceiling": false }],
        }],
        "outbound_calls": { "models.example": 3 },
        "query_capture": [],
        "query_capture_complete": true,
    });
    assert_eq!(status(&cell, &alice).await, expected);
    cell.shutdown().await;
}

/// B-11 and D-6: each of the caller's scopes with its state and its rows, a
/// scope whose capture is off included, and nothing of another person's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b11_the_capture_state_is_of_the_callers_scopes_alone() {
    let search = Search::default().with_query_capture(QueryCapture::new(Vec::new()));
    let cell = common::boot_with_search(search).await;
    let (alice, bob) = (Who::person("sub-alice", ALL), Who::person("sub-bob", ALL));
    let on = json!({ "enabled": true });
    let atlas = "/query-capture?scope=project&project=atlas";
    for (who, path) in [(&alice, atlas), (&bob, "/query-capture")] {
        let (put, _) = call(&cell, Method::PUT, path, who, Some(on.clone())).await;
        assert_eq!(put, StatusCode::OK);
    }
    // Decided on, and nothing written yet: the scope has no name to give.
    let view = status(&cell, &alice).await;
    let scopes = view["query_capture"].as_array().unwrap();
    assert_eq!(scopes.len(), 1, "{view}");
    assert_eq!(scopes[0]["enabled"], true);
    assert_eq!(scopes[0].get("kind"), None);

    let fact = |scope: Value| {
        json!({ "scope": scope, "candidates": [
            { "kind": "fact", "text": "the marmalade recipe is vellichor" }
        ] })
    };
    let project = json!({ "kind": "project", "project": "atlas" });
    for scope in [json!({ "kind": "personal" }), project.clone()] {
        let (put, said) = call(&cell, Method::POST, "/capture", &alice, Some(fact(scope))).await;
        assert!(put.is_success(), "{said}");
    }
    for (who, body) in [
        (&alice, json!({ "query": "marmalade", "scope": project })),
        (&alice, json!({ "query": "marmalade" })),
        (&bob, json!({ "query": "a word of bob's" })),
        (&bob, json!({ "query": "another word of bob's" })),
    ] {
        let (found, said) = call(&cell, Method::POST, "/search", who, Some(body)).await;
        assert_eq!(found, StatusCode::OK, "{said}");
    }
    let view = status(&cell, &alice).await;
    let mut scopes = view["query_capture"].as_array().unwrap().clone();
    scopes.sort_by_key(|scope| scope["kind"].to_string());
    for scope in &mut scopes {
        let id = scope.as_object_mut().unwrap().remove("scope_id");
        assert!(id.is_some_and(|id| id.is_string()));
    }
    assert_eq!(
        json!(scopes),
        json!([
            { "kind": "personal", "enabled": false, "held": 0 },
            { "kind": "project", "key": "atlas", "enabled": true, "held": 1 },
        ])
    );
    let view = status(&cell, &bob).await;
    assert_eq!(view["query_capture"].as_array().unwrap().len(), 1);
    assert_eq!(view["query_capture"][0]["held"], 2);
    // A client credentials token has a subject of its own, and no scope here.
    let view = status(&cell, &Who::service("importer", ALL)).await;
    assert_eq!(view["query_capture"], json!([]));
    cell.shutdown().await;
}

fn manifest(egress: &str, rest: &str) -> Manifest {
    Manifest::parse(&format!(
        r#"
schema_version = "1.0.0"
[app]
name = "aicortex"
org = "statecrafting"
[resources]
egress = [{egress}]
{rest}
[ledger]
schema_version = "1.0.0"
max_record_bytes = 65536
[observability]
metrics_path = "/metrics"
otel = false
[auth]
operator_role = "aicortex_operator"
[contract]
version = "0.1.0"
"#
    ))
    .expect("the manifest parses")
}

/// FR-004: the ceiling is the manifest's, each host with the services that may
/// reach it. A host that no service was granted is in nobody's reach.
#[test]
fn fr004_the_ceiling_is_the_manifests() {
    assert_eq!(ceiling(&manifest("", "[services]")), Vec::new());
    let held = manifest(
        r#""models.example", "idle.example""#,
        r#"
[[capabilities]]
id = "models"
kind = "http.egress"
resource = "models.example"
[services.embedding]
capabilities = ["models"]
[services.ingest]
capabilities = []
"#,
    );
    let host = |host: &str, services: &[&str]| CeilingHost {
        host: host.to_owned(),
        services: services.iter().map(|&name| name.to_owned()).collect(),
    };
    assert_eq!(
        ceiling(&held),
        vec![
            host("models.example", &["embedding"]),
            host("idle.example", &[])
        ]
    );
    assert!(admits(&held, "models.example"));
    assert!(!admits(&held, "idle.example"));
    assert!(!admits(&held, "other.example"));
    let enabled = Feature {
        name: "source:x".to_owned(),
        hosts: vec!["models.example".to_owned(), "other.example".to_owned()],
        service: None,
    };
    let seen = features(&held, &[enabled]);
    let places: Vec<bool> = seen[0].hosts.iter().map(|host| host.in_ceiling).collect();
    assert_eq!(places, [true, false]);
}
