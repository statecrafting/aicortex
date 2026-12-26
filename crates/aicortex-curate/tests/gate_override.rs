//! Served-cell coverage of spec 068 B-1 to B-9 and AC-1, AC-2.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

#[path = "../../aicortex-api/tests/common/mod.rs"]
mod common;
#[path = "common/grant.rs"]
mod grant;

use aicortex_store::{Authority, Eraser, MemoryRepo, ScopeId};
use aicortex_types::{MemoryId, Scope, Status, TrustClass};
use common::{Cell, Who, capture_body};
use rahi_store::{Statement, Value};
use rahi_types::Sub;
use reqwest::{Method, StatusCode};
use serde_json::{Value as Json, json};

const CONTENT: &str = "The webhook signing secret is Qx7mZp2Lw9Tv4Rj8Nc1Kb6Hs3Fd5Ga0Ue for now.";
const JUSTIFICATION: &str = "Approved fixture only: operator prose zyzzyva-justification-068.";
const ROUTE: &str = "/api/v1/gate/overrides";
const ALL: &[&str] = &[
    "memory.read",
    "memory.write",
    "memory.admin",
    "memory.promote",
    "memory.delete",
];

fn alice() -> Who {
    Who::person("sub-alice", ALL)
}
fn scope() -> Scope {
    Scope::personal(Sub::new("sub-alice"))
}
async fn boot() -> Cell {
    common::boot_routed(aicortex_curate::routes::routes(Some(grant::grant()))).await
}

async fn send(
    cell: &Cell,
    method: Method,
    path: &str,
    who: &Who,
    body: Json,
) -> (StatusCode, Json) {
    let response = cell
        .request(method, path, Some(who))
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .unwrap();
    let status = response.status();
    let text = response.text().await.unwrap();
    let body = serde_json::from_str(&text).unwrap_or_else(|_| panic!("{status}: {text}"));
    (status, body)
}

async fn refusal(cell: &Cell) -> String {
    // A batch returns each Decision id without needing to drain the outbox.
    let mut body = capture_body(CONTENT);
    body["candidates"]
        .as_array_mut()
        .unwrap()
        .push(json!({"kind":"observation", "text": CONTENT}));
    let (status, response) = send(cell, Method::POST, "/api/v1/capture", &alice(), body).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["results"][0]["verdict"], "refuse");
    assert_eq!(response["results"][0]["reason_code"], "secret_detected");
    assert!(!response.to_string().contains(CONTENT));
    response["results"][0]["decision"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn request(id: &str) -> Json {
    json!({"refusal_decision": id, "reason_code":"secret_detected", "justification":JUSTIFICATION,
        "candidate":{"kind":"observation", "text":CONTENT, "source":{"system":"override-fixture"}}})
}
async fn submit(cell: &Cell, body: Json) -> (StatusCode, Json) {
    send(cell, Method::POST, ROUTE, &alice(), body).await
}
async fn decisions(cell: &Cell, kind: &str) -> Vec<rahi_ledger::Decision> {
    cell.records()
        .await
        .iter()
        .map(|record| record.decision().unwrap())
        .filter(|decision| decision.kind.as_str() == kind)
        .collect()
}
async fn memory(cell: &Cell, response: &Json) -> aicortex_types::Memory {
    MemoryRepo::new()
        .get(
            &cell.store.handle(),
            &scope(),
            MemoryId::parse(response["memory"].as_str().unwrap()).unwrap(),
        )
        .await
        .unwrap()
        .unwrap()
}
fn assert_refused(status: StatusCode, body: &Json) {
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        body["type"]
            .as_str()
            .unwrap()
            .ends_with("gate_override_refused"),
        "{body}"
    );
    assert!(!body.to_string().contains(CONTENT));
    assert!(!body.to_string().contains(JUSTIFICATION));
}

/// 068 B-1, B-3 to B-7: one atomic admission and its audit and queue records.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr001_one_candidate_one_operator_decision() {
    let cell = boot().await;
    let id = refusal(&cell).await;
    let (status, response) = submit(&cell, request(&id)).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let stored = memory(&cell, &response).await;
    assert_eq!(stored.status, Status::Active);
    assert_eq!(stored.trust, TrustClass::Assertion);
    assert_eq!(stored.actor.id.as_str(), "sub-alice");
    assert_eq!(stored.provenance.source.system.as_str(), "override-fixture");
    let marker = stored.provenance.admission.as_ref().unwrap();
    let marker = serde_json::to_value(marker).unwrap();
    assert!(
        marker
            .to_string()
            .contains(response["decision"].as_str().unwrap())
    );
    assert_eq!(cell.rows("memory").await, 1);
    assert_eq!(cell.rows("gate_override").await, 1);
    assert_eq!(cell.rows("review_item").await, 1);
    assert!(cell.rows("outbox").await > 0);
    let records = decisions(&cell, "gate.override").await;
    assert_eq!(records.len(), 1);
    let payload = records[0].payload.as_value();
    assert_eq!(payload["operator_sub"], "sub-alice");
    assert_eq!(payload["refusal_decision"], id);
    assert_eq!(payload["memory_id"], response["memory"]);
    assert_eq!(payload["scope"], scope().to_string());
    cell.shutdown().await;
}

/// 068 B-3, B-8: normalized bytes are binding, and mismatch does not admit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr002_one_byte_mismatch_and_normalized_resubmission() {
    let cell = boot().await;
    let id = refusal(&cell).await;
    let mut wrong = request(&id);
    wrong["candidate"]["text"] = json!(CONTENT.replace("for now.", "for now!"));
    let (status, body) = submit(&cell, wrong).await;
    assert_refused(status, &body);
    assert_eq!(cell.rows("memory").await, 0);
    assert_eq!(cell.rows("review_item").await, 0);
    let mut normalized = request(&id);
    normalized["candidate"]["text"] = json!(format!("{CONTENT}  \r\n"));
    let (status, body) = submit(&cell, normalized).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(memory(&cell, &body).await.body.text, CONTENT);
    cell.shutdown().await;
}

/// 068 B-3, D-8: the override is bound to the whole refused submission, so a
/// title that was added, changed or left out is a mismatch.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b3_the_title_is_part_of_what_was_refused() {
    let cell = boot().await;
    let refused_with = async |title: Option<&str>| {
        let mut candidate = json!({"kind":"observation", "text":CONTENT});
        if let Some(title) = title {
            candidate["title"] = json!(title);
        }
        let filler = json!({"kind":"observation", "text":CONTENT});
        let body = json!({"candidates":[candidate, filler]});
        let (status, response) = send(&cell, Method::POST, "/api/v1/capture", &alice(), body).await;
        assert_eq!(status, StatusCode::OK, "{response}");
        assert_eq!(response["results"][0]["reason_code"], "secret_detected");
        response["results"][0]["decision"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    for (captured, sent) in [
        (None, Some("Added")),
        (Some("First"), Some("Second")),
        (Some("First"), None),
    ] {
        let mut wrong = request(&refused_with(captured).await);
        if let Some(sent) = sent {
            wrong["candidate"]["title"] = json!(sent);
        }
        assert_refused_tuple(submit(&cell, wrong).await);
    }
    assert_eq!(cell.rows("memory").await, 0);

    let mut same = request(&refused_with(Some("First")).await);
    same["candidate"]["title"] = json!("First  ");
    let (status, body) = submit(&cell, same).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let stored = memory(&cell, &body).await.body;
    assert_eq!(stored.title.as_deref(), Some("First"));
    assert_eq!(stored.text, CONTENT);
    cell.shutdown().await;
}

/// 068 D-9: the store counts the title toward its own ceiling, which no
/// override lifts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b3_no_override_lifts_the_stores_ceiling() {
    let cell = boot().await;
    let long = "a ".repeat(40_000);
    for (text, title) in [(long.as_str(), None), ("note", Some(long.as_str()))] {
        let mut candidate = json!({"kind":"observation", "text":text});
        if let Some(title) = title {
            candidate["title"] = json!(title);
        }
        let filler = json!({"kind":"observation", "text":CONTENT});
        let body = json!({"candidates":[candidate, filler]});
        let (_, response) = send(&cell, Method::POST, "/api/v1/capture", &alice(), body).await;
        assert_eq!(response["results"][0]["reason_code"], "too_large");
        let mut again = request(response["results"][0]["decision"].as_str().unwrap());
        again["reason_code"] = json!("too_large");
        again["candidate"] = candidate;
        let (status, body) = submit(&cell, again).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
    assert_eq!(cell.rows("memory").await, 0);
    cell.shutdown().await;
}

/// 068 B-4: the unique refusal is consumed once, including concurrent requests.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr003_concurrent_and_sequential_duplicates() {
    let cell = boot().await;
    let id = refusal(&cell).await;
    let (first, second) = tokio::join!(submit(&cell, request(&id)), submit(&cell, request(&id)));
    assert_eq!(
        [first.0, second.0]
            .iter()
            .filter(|status| **status == StatusCode::OK)
            .count(),
        1,
        "{first:?} {second:?}"
    );
    assert_eq!(
        [first.0, second.0]
            .iter()
            .filter(|status| **status == StatusCode::CONFLICT)
            .count(),
        1
    );
    let (status, body) = submit(&cell, request(&id)).await;
    assert_refused(status, &body);
    assert_eq!(cell.rows("memory").await, 1);
    assert_eq!(cell.rows("gate_override").await, 1);
    assert_eq!(cell.rows("review_item").await, 1);
    assert_eq!(decisions(&cell, "gate.override").await.len(), 1);
    cell.shutdown().await;
}

/// 068 B-2, B-9: authorization failures neither expose content nor append audit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr004_authorization_is_interactive_and_scoped() {
    let cell = boot().await;
    let id = refusal(&cell).await;
    for who in [
        Who::service("importer", ALL),
        Who::person("sub-alice", &["memory.write"]),
        Who::person("sub-bob", ALL),
    ] {
        let mut body = request(&id);
        body["scope"] = json!({"kind":"personal", "owner":"sub-alice"});
        let (status, body) = send(&cell, Method::POST, ROUTE, &who, body).await;
        assert!(
            status == StatusCode::FORBIDDEN || status == StatusCode::NOT_FOUND,
            "{status}: {body}"
        );
        assert!(!body.to_string().contains(CONTENT));
        assert!(!body.to_string().contains(JUSTIFICATION));
    }
    assert!(decisions(&cell, "gate.override_refused").await.is_empty());
    assert_eq!(cell.rows("gate_override").await, 0);
    // Malformed input cannot echo attacker-controlled enum or scope text.
    let mut malformed = request(&id);
    malformed["candidate"]["kind"] = json!(CONTENT);
    let (status, body) = submit(&cell, malformed).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(!body.to_string().contains(CONTENT));
    cell.shutdown().await;
}

/// 068 B-8, B-9: digest, reason and scope mismatches share one type and counter.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr005_three_mismatches_lock_even_correct_resubmission() {
    let cell = boot().await;
    let id = refusal(&cell).await;
    let mut attempts = vec![request(&id); 3];
    attempts[0]["candidate"]["text"] = json!(format!("{CONTENT}!"));
    attempts[1]["reason_code"] = json!("too_large");
    attempts[2]["scope"] = json!({"kind":"project", "project":"wrong-scope"});
    let mut problem = None;
    for attempt in attempts {
        let (status, body) = submit(&cell, attempt).await;
        assert_refused(status, &body);
        if let Some(expected) = &problem {
            assert_eq!(&body["type"], expected);
        }
        problem = Some(body["type"].clone());
    }
    let state = aicortex_store::GateOverrideRepo::state(&cell.store.handle(), &scope(), &id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(state.locked, 1);
    let (status, body) = submit(&cell, request(&id)).await;
    assert_refused(status, &body);
    assert_eq!(decisions(&cell, "gate.override_refused").await.len(), 4);
    assert_eq!(cell.rows("memory").await, 0);
    cell.shutdown().await;
}

/// 068 B-6, B-9: no operator prose or refused content enters any Decision.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr006_serialized_chain_contains_neither_fixture() {
    let cell = boot().await;
    let id = refusal(&cell).await;
    let mut wrong = request(&id);
    wrong["candidate"]["text"] = json!(format!("{CONTENT}!"));
    assert_refused_tuple(submit(&cell, wrong).await);
    let (status, body) = submit(&cell, request(&id)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let records = cell.records().await;
    let chain = serde_json::to_string(&records).unwrap();
    assert!(!chain.contains(CONTENT));
    assert!(!chain.contains(JUSTIFICATION));
    for decision in records.iter().map(|record| record.decision().unwrap()) {
        assert!(decision.payload.as_value().get("justification").is_none());
    }
    cell.ledger.verify().await.unwrap();
    cell.shutdown().await;
}
fn assert_refused_tuple((status, body): (StatusCode, Json)) {
    assert_refused(status, &body);
}

/// 068 B-6, FR-007: memory and scope erasure remove prose and disable replay.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr007_erasure_destroys_records_and_binding_keys() {
    let cell = boot().await;
    let id = refusal(&cell).await;
    let (status, body) = submit(&cell, request(&id)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let path = format!("/api/v1/memories/{}", body["memory"].as_str().unwrap());
    let (status, body) = send(&cell, Method::DELETE, &path, &alice(), Json::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(cell.rows("gate_override").await, 0);
    assert_refused_tuple(submit(&cell, request(&id)).await);
    let id = refusal(&cell).await;
    let mut wrong = request(&id);
    wrong["candidate"]["text"] = json!("different");
    assert_refused_tuple(submit(&cell, wrong).await);
    assert_eq!(cell.rows("gate_override").await, 1);
    Eraser::new()
        .erase_scope(
            &cell.store.handle(),
            &cell.ledger,
            &scope(),
            &Authority::of(Sub::new("sub-alice")),
            100,
            aicortex_api::capture::now(),
        )
        .await
        .unwrap();
    assert_eq!(cell.rows("gate_override").await, 0);
    assert_eq!(cell.rows("decision_key").await, 0);
    assert_refused_tuple(submit(&cell, request(&id)).await);
    assert_eq!(cell.rows("gate_override").await, 0);
    cell.shutdown().await;
}

/// 068 B-1: a served MCP surface exposes no override route through its tools.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr008_mcp_has_no_override_tool() {
    let cell = common::boot_mounting_routed(
        None,
        Box::new(|api| common::Extra {
            router: aicortex_mcp::router(api.clone()),
            bearer: aicortex_mcp::bearer_routes(aicortex_api::bearer_routes()),
        }),
        aicortex_curate::routes::routes(Some(grant::grant())),
    )
    .await;
    for (method, params) in [
        ("tools/list", json!({})),
        (
            "tools/call",
            json!({"name":"gate.override", "arguments":{}}),
        ),
    ] {
        let response = cell
            .request(Method::POST, "/mcp", Some(&alice()))
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .header(
                "mcp-protocol-version",
                aicortex_mcp::Revision::LATEST.as_str(),
            )
            .body(json!({"jsonrpc":"2.0", "id":1, "method":method, "params":params}).to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let text = response.text().await.unwrap();
        let json: Json = serde_json::from_str(
            text.lines()
                .find_map(|line| line.strip_prefix("data: "))
                .unwrap_or(&text),
        )
        .unwrap();
        if method == "tools/list" {
            let names: Vec<_> = json["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|tool| tool["name"].as_str().unwrap())
                .collect();
            assert_eq!(
                names,
                [
                    "capture", "search", "fetch", "list", "update", "forget", "relate"
                ]
            );
        } else {
            assert!(json.get("error").is_some(), "{json}");
        }
    }
    assert_eq!(cell.rows("gate_override").await, 0);
    cell.shutdown().await;
}

/// 068 AC-2: entropy refusal, ledger fallback, recall, stored marker, acknowledgement.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ac2_entropy_override_recall_acknowledge_and_verify() {
    let cell = boot().await;
    let id = refusal(&cell).await;
    let refused = decisions(&cell, aicortex_gate::KIND_REFUSE).await;
    assert!(
        refused[0]
            .payload
            .as_value()
            .to_string()
            .contains("high-entropy-token")
    );
    // Simulate the outbox's normal pruning so this exercises the ledger fallback.
    cell.store
        .handle()
        .txn(vec![Statement::with_params(
            "DELETE FROM decision_outbox WHERE scope_id = ?1 AND state = 'appended'",
            vec![Value::from(&ScopeId::of(&scope()))],
        )])
        .await
        .unwrap();
    let (status, body) = submit(&cell, request(&id)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, recalled) = send(
        &cell,
        Method::POST,
        "/api/v1/search",
        &alice(),
        json!({"query":"webhook"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{recalled}");
    assert_eq!(recalled["hits"][0]["id"], body["memory"]);
    // Orchestrator resolution: 019's envelope stays unchanged. Assert the
    // admission marker on the stored record returned by the public repository.
    assert!(memory(&cell, &body).await.provenance.admission.is_some());
    let path = format!(
        "/api/v1/review/{}/resolve",
        body["review_item"].as_str().unwrap()
    );
    let (status, response) = send(
        &cell,
        Method::POST,
        &path,
        &alice(),
        json!({"resolution":"acknowledge"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(decisions(&cell, "review.acknowledge").await.len(), 1);
    cell.ledger.verify().await.unwrap();
    cell.shutdown().await;
}

/// 068 B-4: failure after staging admission rolls back every success artifact.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn admission_rolls_back_when_review_insert_fails() {
    let cell = boot().await;
    let id = refusal(&cell).await;
    cell.store
        .handle()
        .txn(vec![Statement::new(
            "CREATE TRIGGER reject_override_review BEFORE INSERT ON review_item
         BEGIN SELECT RAISE(ABORT, 'injected review failure'); END",
        )])
        .await
        .unwrap();
    let (status, body) = submit(&cell, request(&id)).await;
    assert_refused(status, &body);
    for table in ["memory", "gate_override", "review_item"] {
        assert_eq!(cell.rows(table).await, 0, "{table} escaped rollback");
    }
    assert!(decisions(&cell, "gate.override").await.is_empty());
    assert_eq!(decisions(&cell, "gate.override_refused").await.len(), 1);
    cell.store
        .handle()
        .txn(vec![Statement::new("DROP TRIGGER reject_override_review")])
        .await
        .unwrap();
    let (status, body) = submit(&cell, request(&id)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    cell.shutdown().await;
}

/// 068 D-4: another scope's refusal is never read, so it cannot be overridden.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d4_another_scopes_refusal_is_refused_as_not_found() {
    let cell = boot().await;
    let id = refusal(&cell).await;
    let bob = Who::person("sub-bob", ALL);
    let (status, body) = send(&cell, Method::POST, ROUTE, &bob, request(&id)).await;
    assert_refused(status, &body);
    assert_eq!(cell.rows("memory").await, 0);
    assert_eq!(cell.rows("gate_override").await, 0);
    assert!(decisions(&cell, "gate.override").await.is_empty());
    cell.shutdown().await;
}

/// 068 B-5: an override admits a new memory. One that would only merge into a
/// memory the scope already holds is refused, and changes nothing in it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b5_an_override_that_would_merge_is_refused() {
    let cell = boot().await;
    let first = refusal(&cell).await;
    let (status, admitted) = submit(&cell, request(&first)).await;
    assert_eq!(status, StatusCode::OK, "{admitted}");
    let before = memory(&cell, &admitted).await;
    let second = refusal(&cell).await;
    assert_ne!(first, second);
    let (status, body) = submit(&cell, request(&second)).await;
    assert_refused(status, &body);
    assert_eq!(memory(&cell, &admitted).await, before);
    assert_eq!(cell.rows("memory").await, 1);
    assert_eq!(cell.rows("review_item").await, 1);
    assert_eq!(decisions(&cell, "gate.override").await.len(), 1);
    assert_eq!(decisions(&cell, "gate.override_refused").await.len(), 1);
    cell.shutdown().await;
}

/// 068 B-6, B-9: what a caller sends as a refusal's id reaches the chain only
/// when it is one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b9_only_a_refusal_id_is_recorded_as_one() {
    let cell = boot().await;
    let unknown = "memory.gate.refuse-018f0000-0000-7000-8000-00000000abcd";
    let ids = [
        unknown.to_owned(),
        "zyzzyva words of the caller".to_owned(),
        "memory.gate.refuse-zyzzyva".to_owned(),
        unknown.replace("abcd", "ABCD"),
        unknown.replace("gate.refuse", "gate.quarantine"),
    ];
    for id in &ids {
        let (status, body) = submit(&cell, request(id)).await;
        assert_refused(status, &body);
    }
    let records = decisions(&cell, "gate.override_refused").await;
    let recorded: Vec<Json> = records
        .iter()
        .map(|record| record.payload.as_value()["refusal_decision"].clone())
        .collect();
    assert_eq!(recorded.len(), ids.len());
    assert_eq!(recorded.iter().filter(|id| **id == unknown).count(), 1);
    assert_eq!(recorded.iter().filter(|id| id.is_null()).count(), 4);
    for record in &records {
        assert!(!serde_json::to_string(record).unwrap().contains("zyzzyva"));
    }
    cell.shutdown().await;
}
