//! What the tests of coordination in a store share (spec 045). They write grants and
//! deliveries themselves, so that they start from a head of zero.

#![allow(dead_code, unreachable_pub)]

use std::collections::{BTreeMap, BTreeSet};

use aicortex_store::{
    Action, Asked, CoordinationRepo, Decided, Denial, Disposition, Presence, ScopeId, Sender,
    Submission, Submitted,
};
use aicortex_types::{
    CoordinationEvent, CriterionId, ProjectKey, RequestContent, Scope, WorkState,
};
use rahi_store::{Statement, StoreHandle, Value};
use rahi_types::{Sub, UnixSeconds};
use serde_json::json;

use crate::common;

pub const RAHI: &str = "github.com/statecrafting/rahi";
pub const NOW: UnixSeconds = UnixSeconds::new(1_700_000_000);
pub const TABLES: [&str; 7] = [
    "coordination_event",
    "coordination_object",
    "coordination_request",
    "coordination_delivery",
    "coordination_dependency",
    "coordination_grant",
    "outbox",
];

pub fn scope(key: &str) -> Scope {
    Scope::project(common::sub("quillfeather"), ProjectKey::new(key).unwrap())
}

pub fn sender(subject: &str) -> Sender {
    Sender {
        subject: Sub::new(subject),
        client: None,
        presence: Presence::Person,
    }
}

pub async fn run(store: &StoreHandle, sql: &'static str, with: Vec<Value>) {
    let one = vec![Statement::with_params(sql, with)];
    store.txn(one).await.unwrap();
}

pub async fn count(store: &StoreHandle, table: &str) -> i64 {
    #[derive(serde::Deserialize)]
    struct Count {
        count: i64,
    }
    let sql = format!("SELECT COUNT(*) AS count FROM {table}");
    let rows: Vec<Count> = store.query_consistent(sql, vec![]).await.unwrap();
    rows.first().unwrap().count
}

pub async fn counts(store: &StoreHandle) -> Vec<i64> {
    let mut all = Vec::new();
    for table in TABLES {
        all.push(count(store, table).await);
    }
    all
}

pub async fn grant(store: &StoreHandle, scope: &Scope, subject: &str, client: &str, role: &str) {
    let repository = if role == "recipient" { RAHI } else { "" };
    run(
        store,
        "INSERT INTO coordination_grant (scope_id, subject, client, role, repository, may_cancel,
             granted_by, granted) VALUES (?1, ?2, ?3, ?4, ?5, 0, 'quillfeather', 1)",
        vec![
            Value::from(&ScopeId::of(scope)),
            Value::from(subject),
            Value::from(client),
            Value::from(role),
            Value::from(repository),
        ],
    )
    .await;
}

/// A scope where `asker` asks, `a` and `b` work, and `r` and `r2` resolve.
pub async fn opened(store: &StoreHandle, scope: &Scope) {
    run(
        store,
        "INSERT INTO coordination_head (scope_id, epoch, seq) VALUES (?1, 'first', 0)",
        vec![Value::from(&ScopeId::of(scope))],
    )
    .await;
    for (subject, role) in [
        ("asker", "owner"),
        ("a", "recipient"),
        ("b", "recipient"),
        ("r", "resolver"),
        ("r2", "resolver"),
    ] {
        grant(store, scope, subject, "", role).await;
    }
}

/// The transport reached every recipient.
pub async fn delivered(store: &StoreHandle) {
    run(
        store,
        "UPDATE coordination_delivery SET state = 'delivered' WHERE state = 'pending'",
        vec![],
    )
    .await;
}

pub fn content(waits_for: &[&str], wanted: &str) -> RequestContent {
    let commit = "cf2907b633ab7b09b345c734e2678b1c36faf355";
    let waits_for: Vec<_> = waits_for
        .iter()
        .map(|id| json!({ "id": id, "revision": 1 }))
        .collect();
    serde_json::from_value(json!({
        "owner": "asker",
        "recipients": [{ "repository": RAHI }],
        "subject": "the trailing slash",
        "baseline": {
            "kind": "git", "repository": "https://github.com/statecrafting/rahi",
            "algorithm": "sha1", "commit": commit, "tree": commit
        },
        "requestedResult": wanted,
        "acceptance": [{ "id": "fixed", "text": "both forms sign in" }],
        "priority": "normal",
        "dependencies": waits_for
    }))
    .unwrap()
}

/// A submission with the bytes it came in.
#[derive(Clone)]
pub struct Sent {
    pub event: CoordinationEvent,
    pub asked: Asked,
    pub original: Vec<u8>,
}

impl Sent {
    pub fn new(
        scope: &Scope,
        (by, id): (&str, &str),
        (kind, request, version): (&str, &str, Option<u64>),
        asked: Asked,
    ) -> Self {
        let mut data = json!({
            "kind": kind,
            "scope": ScopeId::of(scope).as_str(),
            "conversation": "slash",
            "request": { "id": request, "revision": 1 },
            "producer": { "name": "statecraft-cli", "version": "0.5.0" },
            "actor": by,
            "observedAt": 1_699_999_990
        });
        if let Some(version) = version {
            data.as_object_mut()
                .unwrap()
                .insert("expectedVersion".to_owned(), json!(version));
        }
        let event = json!({
            "specversion": "1.0", "id": id, "source": "urn:test:cli",
            "type": format!("aicortex.coordination.{kind}.v1"),
            "dataschema": "urn:aicortex:coordination:1", "data": data
        });
        let said = match &asked {
            Asked::Create(content) => serde_json::to_value(content).unwrap(),
            Asked::Act(action) => json!(format!("{action:?}")),
        };
        Self {
            original: serde_json::to_vec(&json!({ "event": event, "asked": said })).unwrap(),
            event: serde_json::from_value(event).unwrap(),
            asked,
        }
    }

    pub fn create(scope: &Scope, request: &str, content: RequestContent) -> Self {
        let id = format!("create-{request}");
        let what = ("request-created", request, None);
        Self::new(
            scope,
            ("asker", &id),
            what,
            Asked::Create(Box::new(content)),
        )
    }

    /// A step of the request `q`.
    pub fn step(scope: &Scope, by: &str, kind: &str, version: u64, action: Action) -> Self {
        let id = format!("{kind}-{by}-{version}");
        let what = (kind, "q", Some(version));
        Self::new(scope, (by, &id), what, Asked::Act(action))
    }

    /// Make it about another revision than the first.
    pub fn of_revision(&mut self, revision: u32) {
        let mut event = serde_json::to_value(&self.event).unwrap();
        *event.pointer_mut("/data/request/revision").unwrap() = json!(revision);
        self.event = serde_json::from_value(event).unwrap();
    }

    pub fn submission(&self) -> Submission<'_> {
        Submission {
            event: &self.event,
            asked: &self.asked,
            original: &self.original,
        }
    }
}

pub async fn submit(store: &StoreHandle, scope: &Scope, by: &Sender, sent: &Sent) -> Submitted {
    CoordinationRepo::submit(store, scope, by, sent.submission(), NOW)
        .await
        .unwrap()
}

pub async fn recorded(store: &StoreHandle, scope: &Scope, by: &str, sent: &Sent) -> WorkState {
    match submit(store, scope, &sender(by), sent).await {
        Submitted::Recorded(receipt, _) => receipt.work,
        other => panic!("not recorded: {other:?}"),
    }
}

pub async fn refused(store: &StoreHandle, scope: &Scope, by: &Sender, sent: &Sent) -> Denial {
    let before = counts(store).await;
    let answer = submit(store, scope, by, sent).await;
    assert_eq!(counts(store).await, before, "a refusal wrote something");
    match answer {
        Submitted::Refused(denial) => denial,
        other => panic!("not refused: {other:?}"),
    }
}

pub async fn ready(
    store: &StoreHandle,
    scope: &Scope,
    by: &str,
    sent: &Sent,
) -> aicortex_store::Prepared {
    let by = sender(by);
    let decided = CoordinationRepo::prepare(store, scope, &by, sent.submission(), NOW);
    match decided.await.unwrap() {
        Decided::Ready(prepared) => *prepared,
        other => panic!("not ready: {other:?}"),
    }
}

pub fn found() -> Action {
    Action::Resolve(Disposition {
        accepted: BTreeSet::from([CriterionId::new("fixed").unwrap()]),
        exceptions: BTreeMap::new(),
    })
}
