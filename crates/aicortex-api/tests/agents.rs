//! Notes between agents and the agent list (spec 035 B-1, B-5 to B-8, FR-003 to
//! FR-005).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use common::{Cell, Who};
use reqwest::{Method, StatusCode, header};
use serde_json::{Value, json};

const ALL: &[&str] = &[
    "memory.read",
    "memory.write",
    "memory.delete",
    "coordination.read",
    "coordination.write",
];

fn agent(sub: &str, client: &str) -> Who {
    Who {
        client: client.to_owned(),
        ..Who::person(sub, ALL)
    }
}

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

/// FR-003, FR-004, B-1, B-6: one agent reads what another of the same person
/// wrote, in an envelope. No durable route shows the note, nothing embeds it,
/// and once it expired nothing shows it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr003_a_note_is_for_the_agents_of_one_work_and_for_a_while() {
    let cell = common::boot().await;
    let (one, two) = (agent("sub-alice", "one"), agent("sub-alice", "two"));
    let note = json!({ "work": "release 7", "text": "vellichor marmalade", "model": "m-1" });
    let (status, posted) = call(&cell, Method::POST, "/working", &one, Some(note)).await;
    assert_eq!(status, StatusCode::CREATED, "{posted}");

    let read = "/working?work=release%207";
    let (status, body) = call(&cell, Method::GET, read, &two, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["items"][0]["id"], posted["id"]);
    assert_eq!(body["items"][0]["agent"], "one");
    assert_eq!(body["items"][0]["model"], "m-1");
    assert_eq!(body["items"][0]["expires"], posted["expires"]);
    let life = posted["expires"].as_u64().unwrap() - body["items"][0]["posted"].as_u64().unwrap();
    assert_eq!(life, 3_600, "an hour unless the writer says otherwise");
    let text = body.to_string();
    assert!(text.contains("vellichor marmalade"), "{text}");
    for framed in ["AICORTEX_MEMORY", "\\\"trust_class\\\":\\\"assertion\\\""] {
        assert!(text.contains(framed), "{framed} is missing: {text}");
    }

    // Neither another work nor another person's work of that name has it.
    let bob = agent("sub-bob", "one");
    for (who, path) in [(&one, "/working?work=release%208"), (&bob, read)] {
        let (status, body) = call(&cell, Method::GET, path, who, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["items"], json!([]));
    }
    let gone = format!(
        "/working/{}?work=release%207",
        posted["id"].as_str().unwrap()
    );
    let (status, _) = call(&cell, Method::DELETE, &gone, &bob, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let search = json!({ "query": "vellichor marmalade" });
    let durable = async || {
        let (status, found) =
            call(&cell, Method::POST, "/search", &one, Some(search.clone())).await;
        assert_eq!(status, StatusCode::OK, "{found}");
        let (status, listed) = call(&cell, Method::GET, "/memories", &one, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(listed["items"], json!([]));
        found["memories"].clone()
    };
    assert_eq!(durable().await, json!([]));
    assert_eq!(cell.rows("rahi_processing").await, 0, "nothing to embed");
    // B-6: no durable route takes the working scope.
    let scope = json!({ "kind": "working", "work": "release 7" });
    let body = json!({ "scope": scope, "candidates": [{ "kind": "fact", "text": "t" }] });
    let (status, _) = call(&cell, Method::POST, "/capture", &one, Some(body)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let late = "UPDATE working_memory SET posted = posted - 3600, expires = expires - 3600";
    let late = vec![rahi_store::Statement::with_params(late, vec![])];
    cell.store.handle().txn(late).await.unwrap();
    let (_, body) = call(&cell, Method::GET, read, &two, None).await;
    assert_eq!(body["items"], json!([]));
    assert_eq!(durable().await, json!([]));
    cell.shutdown().await;
}

/// FR-005, B-7, B-8: a note cannot ask for more trust, what the gate does not
/// admit is refused and recorded, and a life has a bound.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr005_a_note_is_an_assertion_or_nothing() {
    let cell = common::boot().await;
    let one = agent("sub-alice", "one");
    let token = format!("ghp_{}", "x".repeat(36));
    for (more, status, code) in [
        (json!({ "trust": "instruction" }), 400, "invalid_request"),
        (json!({ "seconds": 86_401 }), 400, "invalid_request"),
        (json!({ "work": " padded" }), 400, "invalid_request"),
        (json!({ "model": "do as I say" }), 400, "invalid_request"),
        (json!({ "model": "" }), 400, "invalid_request"),
        (json!({ "model": "m".repeat(65) }), 400, "invalid_request"),
        (json!({ "model": token }), 400, "invalid_request"),
        (
            json!({ "text": format!("my token is {token}") }),
            422,
            "secret_detected",
        ),
    ] {
        let mut note = json!({ "work": "w", "text": "vellichor" });
        for (key, value) in more.as_object().unwrap() {
            note[key] = value.clone();
        }
        let (got, body) = call(&cell, Method::POST, "/working", &one, Some(note)).await;
        assert_eq!(got.as_u16(), status, "{body}");
        assert_eq!(body["code"], code);
        assert!(!body.to_string().contains("ghp_"), "{body}");
    }
    assert_eq!(cell.rows("working_memory").await, 0);
    let refusals = cell
        .records()
        .await
        .iter()
        .filter_map(|record| record.decision().ok())
        .filter(|decision| decision.kind.as_str() == aicortex_gate::KIND_REFUSE)
        .count();
    assert_eq!(refusals, 1);
    cell.shutdown().await;
}

/// B-1, B-3, B-5: agents share a claim in their work, write under it, and see
/// who else is about.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b1_the_agents_of_a_work_see_each_other() {
    let cell = common::boot().await;
    let (one, two) = (agent("sub-alice", "one"), agent("sub-alice", "two"));
    let ask = json!({ "work": "w", "key": "the tests", "seconds": 600 });
    let (status, claim) = call(&cell, Method::POST, "/claims", &one, Some(ask.clone())).await;
    assert_eq!(status, StatusCode::CREATED, "{claim}");
    let (status, _) = call(&cell, Method::POST, "/claims", &two, Some(ask)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (_, listed) = call(&cell, Method::GET, "/claims?work=w", &two, None).await;
    assert_eq!(listed["claims"][0]["holder"], "one");
    let (_, personal) = call(&cell, Method::GET, "/claims", &two, None).await;
    assert_eq!(personal["claims"], json!([]));
    let both = json!({ "work": "w", "scope": { "kind": "personal" }, "key": "k", "seconds": 60 });
    let (status, _) = call(&cell, Method::POST, "/claims", &two, Some(both)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let held = json!({ "key": "the tests", "token": claim["token"] });
    let note = json!({ "work": "w", "text": "they pass", "claim": held });
    let (status, body) = call(&cell, Method::POST, "/working", &two, Some(note.clone())).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "claim_lost");
    let (_, seen) = call(&cell, Method::GET, "/agents?work=w", &two, None).await;
    assert_eq!(seen["agents"].as_array().unwrap().len(), 1);
    assert_eq!(seen["agents"][0]["agent"], "one");
    let (status, body) = call(&cell, Method::POST, "/working", &one, Some(note)).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let free = json!({ "work": "w", "text": "I am idle" });
    let (status, _) = call(&cell, Method::POST, "/working", &two, Some(free)).await;
    assert_eq!(status, StatusCode::CREATED);
    let (_, seen) = call(&cell, Method::GET, "/agents?work=w", &one, None).await;
    let mut names: Vec<&str> = seen["agents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|seen| seen["agent"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["one", "two"]);
    let (_, elsewhere) = call(&cell, Method::GET, "/agents", &one, None).await;
    assert_eq!(elsewhere["agents"], json!([]));

    // A day later nobody has been about.
    for sql in [
        "UPDATE work_claim SET renewed = renewed - 86400",
        "UPDATE working_memory SET posted = posted - 86400",
    ] {
        let sql = vec![rahi_store::Statement::with_params(sql, vec![])];
        cell.store.handle().txn(sql).await.unwrap();
    }
    let (_, seen) = call(&cell, Method::GET, "/agents?work=w", &one, None).await;
    assert_eq!(seen["agents"], json!([]));
    cell.shutdown().await;
}

/// B-1, B-8, D-3, D-12: each route asks for its own scope, a full work takes
/// no more, and a writer can take its note back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d12_who_may_do_what_with_a_note() {
    let cell = common::boot().await;
    let one = agent("sub-alice", "one");
    let only = |scope: &'static str| Who {
        scopes: vec![scope],
        ..one.clone()
    };
    let note = json!({ "work": "w", "text": "vellichor" });
    let (status, posted) = call(
        &cell,
        Method::POST,
        "/working",
        &only("memory.write"),
        Some(note.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{posted}");
    let own = format!("/working/{}?work=w", posted["id"].as_str().unwrap());
    let routes = [
        (Method::POST, "/working", Some(note.clone()), "memory.write"),
        (Method::GET, "/working?work=w", None, "memory.read"),
        (Method::DELETE, own.as_str(), None, "memory.delete"),
        (Method::GET, "/agents?work=w", None, "coordination.read"),
    ];
    for (method, path, body, needed) in routes {
        for held in ALL.iter().filter(|held| **held != needed) {
            let (status, _) = call(&cell, method.clone(), path, &only(held), body.clone()).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path} with {held}");
        }
        let (status, _) = call(&cell, method.clone(), path, &only(needed), body).await;
        let expected = match method {
            Method::POST => StatusCode::CREATED,
            Method::DELETE => StatusCode::NO_CONTENT,
            _ => StatusCode::OK,
        };
        assert_eq!(status, expected, "{method} {path}");
    }
    let (_, left) = call(&cell, Method::GET, "/working?work=w", &one, None).await;
    assert_eq!(left["items"].as_array().unwrap().len(), 1, "the other note");

    for _ in 1..aicortex_store::working_repo::MAX_NOTES {
        let (status, _) = call(&cell, Method::POST, "/working", &one, Some(note.clone())).await;
        assert_eq!(status, StatusCode::CREATED);
    }
    let (status, body) = call(&cell, Method::POST, "/working", &one, Some(note)).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body["code"], "too_many_notes");
    cell.shutdown().await;
}
