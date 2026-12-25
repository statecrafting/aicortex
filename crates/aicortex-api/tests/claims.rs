//! The claim routes (spec 035 B-2, B-4, B-8, B-9, FR-001, FR-006 to FR-008).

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

const LIST: &str = "coordination.read";
const HOLD: &str = "coordination.write";

/// An agent of `sub`: the same person through another client.
fn agent(sub: &str, client: &str) -> Who {
    Who {
        client: client.to_owned(),
        ..Who::person(sub, &[LIST, HOLD])
    }
}

async fn call(
    cell: &Cell,
    method: Method,
    path: &str,
    who: &Who,
    body: &Value,
) -> (StatusCode, Value) {
    let response = cell
        .request(method, path, Some(who))
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.to_string())
        .send()
        .await
        .expect("answered");
    let status = response.status();
    let bytes = response.bytes().await.expect("a body");
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn send(cell: &Cell, method: Method, who: &Who, body: &Value) -> (StatusCode, Value) {
    call(cell, method, "/api/v1/claims", who, body).await
}

async fn listed(cell: &Cell, who: &Who) -> Vec<Value> {
    let response = cell
        .request(Method::GET, "/api/v1/claims", Some(who))
        .send()
        .await
        .expect("answered");
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    body["claims"].as_array().expect("a list").clone()
}

/// That `claim` is `holder`'s claim of `vellichor` under `token`, and runs exactly
/// `seconds`. Both its times come from one reading of the clock.
fn assert_claim(claim: &Value, holder: &Who, token: i64, seconds: i64) {
    let at = |name: &str| claim[name].as_i64().expect("a time");
    let expected = json!({
        "key": "vellichor",
        "holder": holder.client,
        "token": token,
        "renewed": at("renewed"),
        "expires": at("renewed") + seconds,
    });
    assert_eq!(*claim, expected);
}

/// Move every claim's times back, as if `seconds` had passed. The routes read the
/// real clock, so the tests move the rows and never wait. A negative number moves
/// them ahead.
async fn pass(cell: &Cell, seconds: i64) {
    let sql = "UPDATE work_claim SET expires = expires - ?1, renewed = renewed - ?1";
    let with = vec![rahi_store::Value::Integer(seconds)];
    cell.store
        .handle()
        .txn(vec![rahi_store::Statement::with_params(sql, with)])
        .await
        .unwrap();
}

async fn sql(cell: &Cell, statement: &str) {
    let statement = rahi_store::Statement::new(statement);
    cell.store.handle().txn(vec![statement]).await.unwrap();
}

/// FR-001, FR-006, FR-007, B-4: two agents of one person ask at once. One gets
/// the claim, the other a 409 naming the holder and the end.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr001_one_of_two_agents_gets_the_claim_and_the_other_learns_who_has_it() {
    let cell = common::boot().await;
    let (one, two) = (agent("sub-alice", "one"), agent("sub-alice", "two"));
    let ask = json!({ "key": "vellichor", "seconds": 600 });
    let (a, b) = tokio::join!(
        send(&cell, Method::POST, &one, &ask),
        send(&cell, Method::POST, &two, &ask)
    );
    let (winner, loser, claim, refusal) = if a.0 == StatusCode::CREATED {
        (&one, &two, a.1, b)
    } else {
        (&two, &one, b.1, a)
    };
    assert_eq!(refusal.0, StatusCode::CONFLICT, "{refusal:?}");
    let token = claim["token"].as_i64().expect("a token");
    assert_claim(&claim, winner, token, 600);
    let refusal = refusal.1;
    assert_eq!(refusal["code"], "claim_held");
    assert_eq!(refusal["type"], "urn:aicortex:problem:claim_held");
    assert_eq!(refusal["holder"], claim["holder"]);
    assert_eq!(refusal["expires"], claim["expires"]);
    assert!(!refusal.to_string().contains("vellichor"), "{refusal}");
    assert_eq!(listed(&cell, loser).await, std::slice::from_ref(&claim));

    // Only the holder renews and releases, and only with its token.
    let renew = |token: i64| json!({ "key": "vellichor", "token": token, "seconds": 900 });
    let release = |token: i64| json!({ "key": "vellichor", "token": token });
    // Taken a minute ahead, so that it is too soon however slow the machine is.
    pass(&cell, -60).await;
    let (status, body) = send(&cell, Method::PATCH, winner, &renew(token)).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body["code"], "renewed_too_soon");
    pass(&cell, 120).await;
    let before = listed(&cell, winner).await;
    for (who, token) in [(loser, token), (winner, token + 1)] {
        for (method, body) in [
            (Method::PATCH, renew(token)),
            (Method::DELETE, release(token)),
        ] {
            let (status, body) = send(&cell, method, who, &body).await;
            assert_eq!(status, StatusCode::CONFLICT);
            assert_eq!(body["code"], "claim_lost");
        }
    }
    // What was refused changed nothing.
    assert_eq!(listed(&cell, winner).await, before);
    let (status, renewed) = send(&cell, Method::PATCH, winner, &renew(token)).await;
    assert_eq!(status, StatusCode::OK, "{renewed}");
    assert_claim(&renewed, winner, token, 900);
    assert!(renewed["renewed"].as_i64() > before[0]["renewed"].as_i64());
    assert_eq!(listed(&cell, loser).await, std::slice::from_ref(&renewed));

    let (status, _) = send(&cell, Method::DELETE, winner, &release(token)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(listed(&cell, winner).await.is_empty());
    pass(&cell, 60).await;
    let (status, next) = send(&cell, Method::POST, loser, &ask).await;
    assert_eq!(status, StatusCode::CREATED, "{next}");
    // A released claim keeps its row, and the token counts up from it (D-7).
    assert_claim(&next, loser, token + 1, 600);
    cell.shutdown().await;
}

/// FR-008, B-9: no memory scope takes a claim or lists one, and reading claims
/// is not taking them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr008_a_claim_needs_a_coordination_scope() {
    let cell = common::boot().await;
    let ask = json!({ "key": "k", "token": 1, "seconds": 60 });
    let writer = Who::person("sub-alice", &["memory.write", "memory.read", LIST]);
    for method in [Method::POST, Method::PATCH, Method::DELETE] {
        let response = cell
            .request(method.clone(), "/api/v1/claims", Some(&writer))
            .body(ask.to_string())
            .send()
            .await
            .expect("answered");
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{method}");
        assert_eq!(
            response.headers()[header::WWW_AUTHENTICATE],
            "Bearer error=\"insufficient_scope\", scope=\"coordination.write\""
        );
    }
    let holder = Who::person("sub-alice", &["memory.read", HOLD]);
    let response = cell
        .request(Method::GET, "/api/v1/claims", Some(&holder))
        .send()
        .await
        .expect("answered");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(cell.rows("work_claim").await, 0);
    cell.shutdown().await;
}

/// B-2, B-8: another person's scope is a 404, a malformed request a 400 that
/// repeats nothing, and a scope at its bound a 429.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b8_what_cannot_be_claimed_is_refused_with_its_reason() {
    let cell = common::boot().await;
    let (alice, bob) = (agent("sub-alice", "one"), agent("sub-bob", "one"));
    let personal = json!({ "kind": "personal", "owner": "sub-alice" });
    let ask = json!({ "scope": personal, "key": "k", "seconds": 60 });
    let (status, _) = send(&cell, Method::POST, &bob, &ask).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let renew = json!({ "scope": personal, "key": "k", "token": 1, "seconds": 60 });
    let release = json!({ "scope": personal, "key": "k", "token": 1 });
    for (method, body) in [(Method::PATCH, renew), (Method::DELETE, release)] {
        let (status, body) = send(&cell, method, &bob, &body).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    }
    let wrong = json!({ "key": "k", "token": "vellichor" });
    for method in [Method::PATCH, Method::DELETE] {
        let (status, body) = send(&cell, method, &alice, &wrong).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(!body.to_string().contains("vellichor"), "{body}");
    }
    for bad in [
        json!({ "key": "vellichor", "seconds": "vellichor" }),
        json!({ "key": "k", "seconds": 60, "vellichor": 1 }),
        json!({ "key": "vellichor", "seconds": 5 }),
        json!({ "key": " vellichor", "seconds": 60 }),
    ] {
        let (status, body) = send(&cell, Method::POST, &alice, &bad).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(!body.to_string().contains("vellichor"), "{body}");
    }
    assert_eq!(cell.rows("work_claim").await, 0);

    let (status, _) = send(&cell, Method::POST, &alice, &ask).await;
    assert_eq!(status, StatusCode::CREATED);
    let fill = "INSERT INTO work_claim (scope_id, claim_key, holder, token, expires, renewed)
        WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 99)
        SELECT scope_id, 'filler ' || i, holder, token, expires, renewed FROM work_claim, n";
    cell.store
        .handle()
        .txn(vec![rahi_store::Statement::with_params(fill, vec![])])
        .await
        .unwrap();
    assert_eq!(listed(&cell, &alice).await.len(), 100);
    let more = json!({ "key": "one more", "seconds": 60 });
    let (status, body) = send(&cell, Method::POST, &alice, &more).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body["code"], "too_many_claims");
    // Bob's scope is another one, and shows none of it.
    assert!(listed(&cell, &bob).await.is_empty());
    let (status, _) = send(&cell, Method::POST, &bob, &more).await;
    assert_eq!(status, StatusCode::CREATED);
    cell.shutdown().await;
}

/// FR-002, FR-007, B-3, D-5: a capture, a correction and a supersession carry a
/// claim. Once it ended or passed on, each is refused whole; without a claim
/// nothing is checked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr002_a_write_under_a_lost_claim_changes_nothing() {
    let cell = common::boot().await;
    let scopes = [LIST, HOLD, "memory.read", "memory.write"];
    let who = |client: &str| Who {
        client: client.to_owned(),
        ..Who::person("sub-alice", &scopes)
    };
    let (one, two) = (who("one"), who("two"));
    let ask = json!({ "key": "vellichor", "seconds": 600 });
    let (status, first) = send(&cell, Method::POST, &one, &ask).await;
    assert_eq!(status, StatusCode::CREATED);
    // FR-007: a refused competitor changes nothing for the holder.
    let (status, _) = send(&cell, Method::POST, &two, &ask).await;
    assert_eq!(status, StatusCode::CONFLICT);

    let claim = json!({ "key": "vellichor", "token": first["token"] });
    let note = |text: &str, claim: &Value| json!({ "claim": claim, "candidates": [{ "kind": "observation", "text": text }] });
    let capture = "/api/v1/capture";
    let mut ids = Vec::new();
    for text in ["the first note", "the second note"] {
        let (status, body) = call(&cell, Method::POST, capture, &one, &note(text, &claim)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        ids.push(body["results"][0]["id"].as_str().expect("an id").to_owned());
    }
    let memory = format!("/api/v1/memories/{}", ids[0]);
    let changes = |claim: &Value| {
        [
            (Method::POST, capture, note("a third note", claim)),
            (
                Method::PATCH,
                memory.as_str(),
                json!({ "claim": claim, "correction": { "text": "it was otherwise" } }),
            ),
            (
                Method::PATCH,
                memory.as_str(),
                json!({ "claim": claim, "superseded_by": ids[1] }),
            ),
        ]
    };
    // Another client with the token does not hold it, and neither does the
    // holder once the claim ended, nor once it passed on.
    let refused = |who: Who| {
        let cell = &cell;
        let changes = changes(&claim);
        async move {
            for (method, path, body) in changes {
                let (status, body) = call(cell, method, path, &who, &body).await;
                assert_eq!(status, StatusCode::CONFLICT, "{body}");
                assert_eq!(body["code"], "claim_lost", "{body}");
                assert!(!body.to_string().contains("vellichor"), "{body}");
            }
            assert_eq!(cell.rows("memory").await, 2);
            assert_eq!(cell.rows("memory WHERE status = 'active'").await, 2);
        }
    };
    refused(two.clone()).await;
    pass(&cell, 700).await;
    refused(one.clone()).await;
    let (status, next) = send(&cell, Method::POST, &two, &ask).await;
    assert_eq!(status, StatusCode::CREATED, "{next}");
    refused(one.clone()).await;

    // When the claims cannot be read to tell why, it is still a conflict.
    let broken = "INSERT INTO work_claim (scope_id, claim_key, holder, token, expires, renewed)
        SELECT scope_id, 'broken', '', 1, expires, renewed FROM work_claim";
    sql(&cell, broken).await;
    let third = note("a third note", &claim);
    let (status, body) = call(&cell, Method::POST, capture, &one, &third).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "conflict", "{body}");
    assert_eq!(cell.rows("memory").await, 2);
    sql(&cell, "DELETE FROM work_claim WHERE claim_key = 'broken'").await;

    // What the gate refuses is refused and recorded for its own reason (013).
    let before = cell.records().await.len();
    let secret = note(
        concat!(
            "my token is ghp_",
            "xxxxxxxxxxxx",
            "xxxxxxxxxxxx",
            "xxxxxxxxxxxx"
        ),
        &claim,
    );
    let (status, body) = call(&cell, Method::POST, capture, &one, &secret).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "secret_detected");
    let recorded = cell.records().await[before..]
        .iter()
        .filter_map(|record| record.decision().ok())
        .any(|decision| decision.kind.as_str() == aicortex_gate::KIND_REFUSE);
    assert!(recorded, "the refusal is in the chain");
    // When the record of a refusal cannot be stored, the lost claim is not why.
    let reject = "CREATE TRIGGER reject BEFORE INSERT ON decision_outbox
        BEGIN SELECT RAISE(ABORT, 'rejected'); END";
    sql(&cell, reject).await;
    let (status, body) = call(&cell, Method::POST, capture, &one, &secret).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "conflict", "{body}");
    sql(&cell, "DROP TRIGGER reject").await;

    // The new holder writes, and so does a client that names no claim.
    let held = json!({ "key": "vellichor", "token": next["token"] });
    let [_, correction, _] = changes(&held);
    let (status, body) = call(&cell, correction.0, correction.1, &two, &correction.2).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let free = common::capture_body("a note nobody claimed");
    let (status, body) = call(&cell, Method::POST, capture, &one, &free).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(cell.rows("memory").await, 4);
    cell.shutdown().await;
}
