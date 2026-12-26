//! The credential routes (spec 065 B-4, B-7, FR-003, FR-006, FR-007, AC-2).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use std::sync::{Arc, Mutex};

use aicortex_api::ApiScope;
use aicortex_api::credentials::{KeyError, KeyReader, routes};
use aicortex_store::{
    CredentialAccount, CredentialLabel, CredentialRepo, SealingKey, SourceSecret,
};
use aicortex_types::{Scope, SourceSystem};
use common::{Cell, Who};
use rahi_types::{Sub, UnixSeconds};
use reqwest::Method;
use serde_json::{Value, json};

const PLAINTEXT: &str = "abcd-efgh-ijkl-mnop-app-password";
const LABEL: &str = "home@example.org";
const MINE: &str = "/api/v1/scopes/personal/credentials";
const MAIL: &str = "/api/v1/scopes/personal/credentials/mail";

/// What a deployment set as its key.
type Key = fn() -> Result<SealingKey, KeyError>;

/// A cell whose deployment set `key`: a key, nothing, or no key at all.
async fn cell(key: Key) -> Cell {
    let reader: KeyReader = Arc::new(move |_| Box::pin(async move { key() }));
    common::boot_routed(routes(reader, ["mail".to_owned()].into())).await
}

fn ready() -> Result<SealingKey, KeyError> {
    Ok(SealingKey::derive(&[1; 32]).unwrap())
}

fn alice() -> Who {
    Who::person("alice", &["credential.manage"])
}

fn body(secret: &str) -> Value {
    json!({ "label": LABEL, "secret": secret })
}

/// Send one request and keep the answer's text in `seen`.
async fn send(
    cell: &Cell,
    seen: &Mutex<Vec<String>>,
    (method, path, body): (Method, &str, Option<String>),
    who: &Who,
) -> (u16, Value) {
    let mut request = cell.request(method, path, Some(who));
    if let Some(body) = body {
        request = request
            .header("content-type", "application/json")
            .body(body);
    }
    let answer = request.send().await.unwrap();
    let status = answer.status().as_u16();
    let headers = format!("{:?}", answer.headers());
    let text = answer.text().await.unwrap();
    let json = serde_json::from_str(&text).unwrap_or(Value::Null);
    seen.lock().unwrap().extend([headers, text]);
    (status, json)
}

/// B-4, B-7, B-8, FR-003: a credential is stored, replaced, listed and deleted,
/// and neither an answer nor the ledger holds the secret, nor the ledger the
/// label.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b4_a_person_stores_lists_and_deletes_and_never_reads_a_secret() {
    let cell = cell(ready).await;
    let mut events = cell.events.subscribe();
    let (seen, alice) = (Mutex::default(), alice());
    let put = |secret: &str| (Method::PUT, MAIL, Some(body(secret).to_string()));

    let (status, first) = send(&cell, &seen, put(PLAINTEXT), &alice).await;
    assert_eq!((status, &first["replaced"]), (201, &json!(false)));
    let (status, again) = send(&cell, &seen, put(PLAINTEXT), &alice).await;
    assert_eq!((status, &again["replaced"]), (200, &json!(true)));
    assert_eq!(first["credential_id"], again["credential_id"]);

    let (status, listing) = send(&cell, &seen, (Method::GET, MINE, None), &alice).await;
    assert_eq!(status, 200);
    let held = listing["credentials"].as_array().unwrap();
    assert_eq!(held.len(), 1);
    let fields: Vec<_> = held[0].as_object().unwrap().keys().collect();
    assert_eq!(
        fields,
        [
            "created",
            "credential_id",
            "key_id",
            "label",
            "rotated",
            "source_id"
        ]
    );
    assert_eq!(
        (&held[0]["label"], &held[0]["source_id"]),
        (&json!(LABEL), &json!("mail"))
    );
    assert_eq!(held[0]["key_id"], ready().unwrap().id());

    let id = first["credential_id"].as_str().unwrap();
    let one = format!("{MINE}/{id}");
    // Not another person's to see or to delete.
    let bob = Who::person("bob", &["credential.manage"]);
    let (status, listing) = send(&cell, &seen, (Method::GET, MINE, None), &bob).await;
    assert_eq!((status, listing), (200, json!({ "credentials": [] })));
    for (who, expected) in [(&bob, 404), (&alice, 204), (&alice, 404)] {
        let (status, _) = send(&cell, &seen, (Method::DELETE, &one, None), who).await;
        assert_eq!(status, expected);
    }
    assert_eq!(cell.rows("source_credentials").await, 0);
    assert!(
        events.try_recv().is_err(),
        "nothing goes to the event stream"
    );

    let records: Vec<_> = cell.records().await;
    let ledger = format!("{records:?}");
    for reason in [
        "credential_write",
        "credential_replace",
        "credential_delete",
    ] {
        assert!(ledger.contains(reason), "{reason}");
    }
    assert!(!ledger.contains(LABEL) && !ledger.contains(PLAINTEXT));
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .all(|text| !text.contains(PLAINTEXT))
    );
    cell.shutdown().await;
}

/// B-1, B-4, D-21: a path names each of a person's scopes, and a credential is
/// reached only in the one it was stored for. A `PUT` answers two fields.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b4_a_path_names_the_scope_a_credential_is_in() {
    let cell = cell(ready).await;
    let (seen, alice) = (Mutex::default(), alice());
    let paths = ["personal", "project:apollo", "shared:apollo"]
        .map(|scope| format!("/api/v1/scopes/{scope}/credentials"));
    let mut ids = Vec::new();
    for path in &paths {
        let put = (Method::PUT, format!("{path}/mail"), body(PLAINTEXT));
        let put = (put.0, put.1.as_str(), Some(put.2.to_string()));
        let (status, answer) = send(&cell, &seen, put, &alice).await;
        let id = answer["credential_id"].as_str().unwrap().to_owned();
        let whole = json!({ "credential_id": id, "replaced": false });
        assert_eq!((status, answer), (201, whole), "{path}");
        ids.push(id);
    }
    for (path, id) in paths.iter().zip(&ids) {
        let (_, listing) = send(&cell, &seen, (Method::GET, path, None), &alice).await;
        let held = listing["credentials"].as_array().unwrap();
        assert_eq!(held.len(), 1, "{path}: {listing}");
        assert_eq!(held[0]["credential_id"], id.as_str(), "{path}");
    }
    for (path, other) in paths.iter().zip(ids.iter().cycle().skip(1)) {
        let one = format!("{path}/{other}");
        let (status, _) = send(&cell, &seen, (Method::DELETE, &one, None), &alice).await;
        assert_eq!(status, 404, "{one} is in another scope");
    }
    for (left, (path, id)) in paths.iter().zip(&ids).enumerate() {
        let one = format!("{path}/{id}");
        let (status, _) = send(&cell, &seen, (Method::DELETE, &one, None), &alice).await;
        assert_eq!(status, 204, "{one}");
        let rows = cell.rows("source_credentials").await;
        assert_eq!(usize::try_from(rows).unwrap(), 2 - left);
    }
    cell.shutdown().await;
}

/// FR-003: a body that is refused is not quoted, whatever is wrong with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr003_a_refused_body_is_not_quoted() {
    let cell = cell(ready).await;
    let (seen, alice) = (Mutex::default(), alice());
    let long = PLAINTEXT.repeat(200);
    for (text, expected) in [
        (json!(PLAINTEXT).to_string(), 400),
        (
            json!({ "label": LABEL, "secret": [PLAINTEXT] }).to_string(),
            400,
        ),
        (
            json!({ "label": LABEL, "secret": "x", PLAINTEXT: 1 }).to_string(),
            400,
        ),
        (format!("{{\"label\":\"x\",\"secret\":\"{PLAINTEXT}"), 400),
        (
            json!({ "label": "a\nb", "secret": PLAINTEXT }).to_string(),
            400,
        ),
        (json!({ "label": "", "secret": PLAINTEXT }).to_string(), 400),
        (body("").to_string(), 400),
        (body(&long).to_string(), 400),
        (body(&long.repeat(6)).to_string(), 413),
    ] {
        let (status, _) = send(&cell, &seen, (Method::PUT, MAIL, Some(text)), &alice).await;
        assert_eq!(status, expected);
    }
    // No adapter of that name is registered.
    let other = format!("{MINE}/chat");
    let stored = Some(body(PLAINTEXT).to_string());
    let (status, _) = send(&cell, &seen, (Method::PUT, &other, stored), &alice).await;
    assert_eq!(status, 404);
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .all(|text| !text.contains(PLAINTEXT))
    );
    assert_eq!(cell.rows("source_credentials").await, 0);
    cell.shutdown().await;
}

fn all() -> [(Method, &'static str, Option<String>); 3] {
    [
        (Method::GET, MINE, None),
        (Method::PUT, MAIL, Some(body(PLAINTEXT).to_string())),
        (Method::DELETE, MAIL, None),
    ]
}

/// FR-007, D-25: a client acting as itself, a token without
/// `credential.manage`, whatever else it holds, and another person's scope are
/// refused on every route.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr007_only_the_owner_in_person_reaches_a_credential() {
    let cell = cell(ready).await;
    let seen = Mutex::default();
    let agent = Who::service("agent", &["credential.manage"]);
    let others: Vec<&'static str> = ApiScope::ALL
        .iter()
        .map(|scope| scope.as_str())
        .filter(|scope| *scope != "credential.manage")
        .collect();
    let without = Who::person("alice", &others);
    for request in all() {
        let (status, problem) = send(&cell, &seen, request.clone(), &agent).await;
        assert_eq!(
            (status, &problem["code"]),
            (403, &json!("interactive_principal_required"))
        );
        let (status, _) = send(&cell, &seen, request, &without).await;
        assert_eq!(status, 403);
    }
    let elsewhere = "/api/v1/scopes/personal:bob/credentials";
    let (status, _) = send(&cell, &seen, (Method::GET, elsewhere, None), &alice()).await;
    assert_eq!(status, 400, "a path cannot name another person's scope");
    assert_eq!(cell.rows("source_credentials").await, 0);
    assert!(!format!("{:?}", cell.records().await).contains(LABEL));
    cell.shutdown().await;
}

/// Store a credential for alice, as an earlier boot with a key did.
async fn held(cell: &Cell) -> String {
    let by = Sub::new("alice");
    let (scope, source) = (
        Scope::personal(by.clone()),
        SourceSystem::new("mail").unwrap(),
    );
    let label = CredentialLabel::new(LABEL.to_owned()).unwrap();
    let account = CredentialAccount {
        scope: &scope,
        source: &source,
        label: &label,
    };
    let secret = SourceSecret::new(PLAINTEXT.as_bytes().to_vec()).unwrap();
    let (key, at) = (ready().unwrap(), UnixSeconds::new(1_800_000_000));
    CredentialRepo::put(&cell.store.handle(), &account, &secret, &key, &by, at)
        .await
        .unwrap()
        .id
}

/// B-3, FR-006, D-22: without a usable key nothing is stored, and each state is
/// refused by its own name. Listing and deleting work, a deletion is recorded,
/// and the rest of the cell serves.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr006_without_a_key_only_storing_is_refused() {
    let states: [(Key, &str); 2] = [
        (|| Err(KeyError::Absent), "credentials_unavailable"),
        (|| Err(KeyError::Malformed), "credential_key_malformed"),
    ];
    for (key, code) in states {
        let cell = cell(key).await;
        let (seen, alice) = (Mutex::default(), alice());
        let id = held(&cell).await;

        let put = (Method::PUT, MAIL, Some(body(PLAINTEXT).to_string()));
        let (status, problem) = send(&cell, &seen, put, &alice).await;
        assert_eq!((status, &problem["code"]), (503, &json!(code)));

        let (status, listing) = send(&cell, &seen, (Method::GET, MINE, None), &alice).await;
        assert_eq!(status, 200, "{code}: {listing}");
        assert_eq!(listing["credentials"][0]["credential_id"], id.as_str());
        assert_eq!(listing["credentials"][0]["rotated"], Value::Null);

        let one = format!("{MINE}/{id}");
        for expected in [204, 404] {
            let (status, _) = send(&cell, &seen, (Method::DELETE, &one, None), &alice).await;
            assert_eq!(status, expected, "{code}");
        }
        assert_eq!(cell.rows("source_credentials").await, 0);
        let ledger = format!("{:?}", cell.records().await);
        assert!(ledger.contains("credential_delete"), "{code}");
        assert!(!ledger.contains(LABEL) && !ledger.contains(PLAINTEXT));
        assert!(
            seen.lock()
                .unwrap()
                .iter()
                .all(|text| !text.contains(PLAINTEXT))
        );

        let memory = Some(common::capture_body("the cell still serves").to_string());
        let capture = (Method::POST, "/api/v1/capture", memory);
        let writer = Who::person("alice", &["memory.write"]);
        let (status, _) = send(&cell, &seen, capture, &writer).await;
        assert!((200..300).contains(&status), "{status}");
        cell.shutdown().await;
    }
}
