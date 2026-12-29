//! Requests between sessions, over HTTP (spec 045 B-2, B-3, B-8).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use aicortex_store::ScopeId;
use aicortex_types::{ProjectKey, Scope};
use common::{Cell, Who};
use rahi_types::Sub;
use reqwest::{Method, StatusCode, header};
use serde_json::{Value, json};

const WRITE: &str = "coordination.write";
const ADMIN: &str = "coordination.admin";
const RAHI: &str = "github.com/statecrafting/rahi";
const REQUESTS: &str = "/api/v1/coordination/requests";
const Q: &str = "0194f0a4-7c1e-7b3a-9d53-0c6f1a2b3c4d";
const OTHER: &str = "0194f0a4-7c1e-7b3a-9d53-0c6f1a2b3c4e";

fn person(sub: &str) -> Who {
    Who::person(sub, &[WRITE])
}

fn scope_id() -> String {
    let scope = Scope::project(
        Sub::new("quillfeather"),
        ProjectKey::new("almanac").unwrap(),
    );
    ScopeId::of(&scope).as_str().to_owned()
}

/// A scope of `quillfeather`, where `asker` asks, `a` works and `r` and the client
/// `robot` resolve.
async fn opened() -> Cell {
    let cell = common::boot().await;
    let mut sql = vec![rahi_store::Statement::with_params(
        "INSERT INTO coordination_head (scope_id, epoch, seq) VALUES (?1, 'first', 0)",
        vec![rahi_store::Value::from(scope_id().as_str())],
    )];
    for (subject, role, repository) in [
        ("asker", "owner", ""),
        ("a", "recipient", RAHI),
        ("r", "resolver", ""),
        ("robot", "resolver", ""),
    ] {
        let with = [&scope_id(), subject, role, repository].map(rahi_store::Value::from);
        sql.push(rahi_store::Statement::with_params(
            "INSERT INTO coordination_grant (scope_id, subject, client, role, repository,
                 may_cancel, granted_by, granted) VALUES (?1, ?2, '', ?3, ?4, 0, 'quillfeather', 1)",
            with.to_vec(),
        ));
    }
    cell.store.handle().txn(sql).await.unwrap();
    cell
}

fn content() -> Value {
    let commit = "cf2907b633ab7b09b345c734e2678b1c36faf355";
    json!({
        "owner": "asker",
        "recipients": [{ "repository": RAHI }],
        "subject": "the trailing slash",
        "baseline": {
            "kind": "git", "repository": "https://github.com/statecrafting/rahi",
            "algorithm": "sha1", "commit": commit, "tree": commit
        },
        "requestedResult": "a vellichor",
        "acceptance": [{ "id": "fixed", "text": "both forms sign in" }],
        "priority": "normal"
    })
}

/// A body: the event of `kind` that `by` sends about `request`, and `rest`.
fn sent(by: &str, kind: &str, request: &str, version: Option<u64>, rest: &Value) -> Value {
    let mut data = json!({
        "kind": kind,
        "scope": scope_id(),
        "conversation": "slash",
        "request": { "id": request, "revision": 1 },
        "producer": { "name": "statecraft-cli", "version": "0.5.0" },
        "actor": by,
        "observedAt": 1_699_999_990
    });
    if let Some(version) = version {
        data["expectedVersion"] = json!(version);
    }
    let mut body = json!({
        "scope": { "kind": "project", "project": "almanac", "owner": "quillfeather" },
        "event": {
            "specversion": "1.0", "id": format!("{kind}-{by}-{request}"),
            "source": "urn:test:cli", "type": format!("aicortex.coordination.{kind}.v1"),
            "dataschema": "urn:aicortex:coordination:1", "data": data
        }
    });
    for (name, value) in rest.as_object().unwrap() {
        body[name] = value.clone();
    }
    body
}

fn creation() -> Value {
    let content = json!({ "content": content() });
    sent("asker", "request-created", Q, None, &content)
}

async fn post(cell: &Cell, path: &str, who: &Who, body: &Value) -> (StatusCode, Value) {
    let response = cell
        .request(Method::POST, path, Some(who))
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

async fn step(
    cell: &Cell,
    by: &str,
    kind: &str,
    version: Option<u64>,
    rest: Value,
) -> (StatusCode, Value) {
    let path = format!("{REQUESTS}/{Q}/transitions");
    let body = sent(by, kind, Q, version, &rest);
    post(cell, &path, &person(by), &body).await
}

async fn refused(cell: &Cell, who: &Who, body: &Value) -> (u16, String) {
    let before = cell.rows("coordination_event").await;
    let (status, told) = post(cell, REQUESTS, who, body).await;
    assert_eq!(cell.rows("coordination_event").await, before);
    assert!(!told.to_string().contains("vellichor"), "{told}");
    let code = told["code"].as_str().unwrap_or_default().to_owned();
    if !code.is_empty() {
        assert_eq!(told["type"], format!("urn:aicortex:problem:{code}"));
    }
    (status.as_u16(), code)
}

/// The work of one request from end to end, and what a sender that is late is told.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_goes_from_its_creation_to_its_resolution() {
    let cell = opened().await;
    let (status, first) = post(&cell, REQUESTS, &person("asker"), &creation()).await;
    assert_eq!(status, StatusCode::CREATED, "{first}");
    assert_eq!(first["request"], json!({ "id": Q, "revision": 1 }));
    assert_eq!(first["work"], "open");
    assert_eq!(first["repeated"], false);

    // The same bytes again: the same receipt. Other bytes: a conflict.
    let (status, mut again) = post(&cell, REQUESTS, &person("asker"), &creation()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again["repeated"], true);
    again["repeated"] = json!(false);
    assert_eq!(again, first);
    let mut other = creation();
    other["content"]["subject"] = json!("something else");
    let conflict = (409, "identity_conflict".to_owned());
    assert_eq!(refused(&cell, &person("asker"), &other).await, conflict);

    // Nothing is delivered before the recipient fetches it.
    let one = json!({ "recipient": 0 });
    let (status, told) = step(&cell, "a", "work-accepted", Some(1), one.clone()).await;
    assert_eq!(
        (status.as_u16(), &told["code"]),
        (409, &json!("delivery_state"))
    );
    let delivered = "UPDATE coordination_delivery SET state = 'delivered'";
    let delivered = rahi_store::Statement::new(delivered);
    cell.store.handle().txn(vec![delivered]).await.unwrap();

    for (kind, version, rest, work) in [
        ("delivery-acknowledged", None, one.clone(), "open"),
        ("work-accepted", Some(1), one, "accepted"),
        ("work-reported", Some(2), json!({}), "reported"),
    ] {
        let (status, told) = step(&cell, "a", kind, version, rest).await;
        assert_eq!(status, StatusCode::OK, "{kind}: {told}");
        assert_eq!(told["work"], work, "{kind}");
    }
    let found = json!({ "disposition": { "accepted": ["fixed"], "exceptions": {} } });
    let (status, told) = step(&cell, "a", "request-resolved", Some(3), found.clone()).await;
    assert_eq!(
        (status.as_u16(), &told["code"]),
        (403, &json!("not_permitted"))
    );
    let (status, told) = step(&cell, "r", "request-resolved", Some(2), found.clone()).await;
    assert_eq!(
        (status.as_u16(), &told["code"]),
        (409, &json!("stale_version"))
    );
    assert_eq!(told["current"], json!({ "revision": 1, "version": 3 }));
    let (status, told) = step(&cell, "r", "request-resolved", Some(3), found).await;
    assert_eq!(
        (status, &told["work"]),
        (StatusCode::OK, &json!("resolved"))
    );
    let (status, told) = step(&cell, "asker", "request-cancelled", Some(4), json!({})).await;
    assert_eq!(
        (status.as_u16(), &told["code"]),
        (409, &json!("request_closed"))
    );
    cell.shutdown().await;
}

/// The token lets a client reach the route. The grants decide the rest, and one
/// answer stands for everything that a caller may not know of.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn neither_a_token_nor_a_name_in_the_body_lets_anybody_in() {
    let cell = opened().await;
    let unknown = (404, "not_found".to_owned());
    let mut stranger = creation();
    stranger["event"]["data"]["actor"] = json!("nobody");
    assert_eq!(refused(&cell, &person("nobody"), &stranger).await, unknown);
    let mut nowhere = creation();
    nowhere["scope"]["project"] = json!("no-such-project");
    assert_eq!(refused(&cell, &person("asker"), &nowhere).await, unknown);
    let (status, told) = step(&cell, "asker", "request-cancelled", Some(1), json!({})).await;
    assert_eq!((status.as_u16(), &told["code"]), (404, &json!("not_found")));

    // Somebody with a grant does not become somebody else by saying so.
    let forged = refused(&cell, &person("a"), &creation()).await;
    assert_eq!(forged, (422, "contradiction".to_owned()));
    // No memory scope, and not the scope to read, reaches the route.
    let reader = ["memory.write", "memory.admin", "coordination.read"];
    let (status, _) = refused(&cell, &Who::person("asker", &reader), &creation()).await;
    assert_eq!(status, 403);

    // A client that acts as itself resolves only what its owner left to machines.
    let (status, _) = post(&cell, REQUESTS, &person("asker"), &creation()).await;
    assert_eq!(status, StatusCode::CREATED);
    let found = json!({ "disposition": { "accepted": ["fixed"], "exceptions": {} } });
    let body = sent("robot", "request-resolved", Q, Some(1), &found);
    let robot = Who::service("robot", &[WRITE]);
    let path = format!("{REQUESTS}/{Q}/transitions");
    let (status, told) = post(&cell, &path, &robot, &body).await;
    let person_needed = json!("interactive_principal_required");
    assert_eq!((status.as_u16(), &told["code"]), (403, &person_needed));
    cell.shutdown().await;
}

/// What is out of shape is refused by a name, and never by repeating it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_submission_out_of_shape_is_refused_by_name() {
    let cell = opened().await;
    let long = Q.to_uppercase();
    let cases: [(&str, Value, &str); 10] = [
        (
            "/event/dataschema",
            json!("urn:vellichor"),
            "unsupported_version",
        ),
        ("/event/specversion", json!("0.3"), "unsupported_version"),
        ("/event/data/kind", json!("vellichor"), "unknown_kind"),
        ("/event/type", json!("vellichor"), "invalid_request"),
        ("/scope/kind", json!("personal"), "invalid_request"),
        ("/content/priority", json!("vellichor"), "invalid_request"),
        ("/event/data/request/id", json!("vellichor"), "request_id"),
        ("/event/data/request/id", json!(long), "request_id"),
        (
            "/content/dependencies",
            json!([{ "id": "vellichor", "revision": 1 }]),
            "request_id",
        ),
        (
            "/content/follows",
            json!({ "id": "vellichor", "revision": 1 }),
            "request_id",
        ),
    ];
    for (at, value, code) in cases {
        let mut body = creation();
        let (parent, name) = at.rsplit_once('/').unwrap();
        body.pointer_mut(parent).unwrap()[name] = value;
        let told = refused(&cell, &person("asker"), &body).await;
        assert_eq!(told, (400, code.to_owned()), "{at}");
    }
    for at in ["", "/event/data", "/content"] {
        let mut body = creation();
        body.pointer_mut(at).unwrap()["vellichor"] = json!(1);
        let told = refused(&cell, &person("asker"), &body).await;
        assert_eq!(told, (400, "unknown_field".to_owned()), "{at}");
    }

    let (status, _) = post(&cell, REQUESTS, &person("asker"), &creation()).await;
    assert_eq!(status, StatusCode::CREATED);
    // What another step needs, what this one lacks, and what is no step.
    for (kind, rest) in [
        ("request-cancelled", json!({ "recipient": 0 })),
        ("work-accepted", json!({})),
        ("request-resolved", json!({})),
        ("request-revised", json!({})),
        ("request-created", json!({ "content": content() })),
    ] {
        let (status, told) = step(&cell, "asker", kind, Some(1), rest).await;
        assert_eq!(
            (status.as_u16(), &told["code"]),
            (400, &json!("invalid_request")),
            "{kind}"
        );
    }
    // The path and the event name one request.
    let body = sent("asker", "request-cancelled", Q, Some(1), &json!({}));
    let path = format!("{REQUESTS}/{OTHER}/transitions");
    let (status, told) = post(&cell, &path, &person("asker"), &body).await;
    assert_eq!(
        (status.as_u16(), &told["field"]),
        (422, &json!("request.id"))
    );
    assert_eq!(cell.rows("coordination_event").await, 1);
    cell.shutdown().await;
}

/// D-34: what a person has to decide needs a token with `coordination.admin`, which
/// a client that somebody signed in does not have by itself. The scope alone reaches
/// no route, stands for no grant, and does not make a person of a program.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_a_token_for_deciding_in_person_decides_in_person() {
    let cell = opened().await;
    let mut body = creation();
    body["content"]["acceptance"][0]["humanDecision"] = json!(true);
    let (status, told) = post(&cell, REQUESTS, &person("asker"), &body).await;
    assert_eq!(status, StatusCode::CREATED, "{told}");

    let path = format!("{REQUESTS}/{Q}/transitions");
    let found = json!({ "disposition": { "accepted": ["fixed"], "exceptions": {} } });
    let resolve = |by: &str| sent(by, "request-resolved", Q, Some(1), &found);
    let cancel = |by: &str| sent(by, "request-cancelled", Q, Some(1), &json!({}));
    let needed = "interactive_principal_required";
    let robot = Who::service("robot", &[WRITE, ADMIN]);
    let nobody = Who::person("nobody", &[WRITE, ADMIN]);
    for (who, body, status, code) in [
        (person("r"), resolve("r"), 403, needed),
        (robot, resolve("robot"), 403, needed),
        (person("asker"), cancel("asker"), 403, needed),
        // The owner of the scope has no grant, and needs none only as a person.
        (
            person("quillfeather"),
            cancel("quillfeather"),
            404,
            "not_found",
        ),
        (nobody, cancel("nobody"), 404, "not_found"),
    ] {
        let (told, answer) = post(&cell, &path, &who, &body).await;
        assert_eq!((told.as_u16(), &answer["code"]), (status, &json!(code)));
    }
    let alone = Who::person("r", &[ADMIN]);
    let (status, _) = post(&cell, &path, &alone, &resolve("r")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(cell.rows("coordination_event").await, 1);

    let decides = Who::person("quillfeather", &[WRITE, ADMIN]);
    let (status, told) = post(&cell, &path, &decides, &cancel("quillfeather")).await;
    assert_eq!(
        (status, &told["work"]),
        (StatusCode::OK, &json!("cancelled"))
    );
    cell.shutdown().await;
}
