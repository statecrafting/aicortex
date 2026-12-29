//! Requests in a store that others write to at the same time (spec 045 B-2 to
//! B-5, D-25, D-26). The scenario numbers are those of
//! `specs/045-durable-coordination-protocol/fixtures/scenarios.md`.
//!
//! Most of these write their deliveries and grants themselves, so that they start
//! from a head of zero. What a consumer reads and fetches is in `reading`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;
#[path = "coordination_recovery/reading.rs"]
mod reading;

use std::collections::{BTreeMap, BTreeSet};

use aicortex_store::{
    Action, Asked, Authority, CoordinationGrants, CoordinationRepo, Decided, Denial, Disposition,
    Eraser, GrantChange, GrantKey, Refusal, ScopeId, Sender, Submission, Submitted,
};
use aicortex_types::{
    CoordinationEvent, CoordinationRole, CriterionId, ProjectKey, RequestContent, RequestId, Scope,
    WorkState,
};
use common::Fixture;
use rahi_store::{Statement, StoreHandle, Value};
use rahi_types::{Sub, UnixSeconds};
use serde_json::json;

const RAHI: &str = "github.com/statecrafting/rahi";
const NOW: UnixSeconds = UnixSeconds::new(1_700_000_000);
const TABLES: [&str; 7] = [
    "coordination_event",
    "coordination_object",
    "coordination_request",
    "coordination_delivery",
    "coordination_dependency",
    "coordination_grant",
    "outbox",
];

fn scope(key: &str) -> Scope {
    Scope::project(common::sub("quillfeather"), ProjectKey::new(key).unwrap())
}

fn sender(subject: &str) -> Sender {
    Sender {
        subject: Sub::new(subject),
        client: None,
        interactive: true,
    }
}

async fn run(store: &StoreHandle, sql: &'static str, with: Vec<Value>) {
    let one = vec![Statement::with_params(sql, with)];
    store.txn(one).await.unwrap();
}

async fn count(store: &StoreHandle, table: &str) -> i64 {
    #[derive(serde::Deserialize)]
    struct Count {
        count: i64,
    }
    let sql = format!("SELECT COUNT(*) AS count FROM {table}");
    let rows: Vec<Count> = store.query_consistent(sql, vec![]).await.unwrap();
    rows.first().unwrap().count
}

async fn counts(store: &StoreHandle) -> Vec<i64> {
    let mut all = Vec::new();
    for table in TABLES {
        all.push(count(store, table).await);
    }
    all
}

async fn grant(store: &StoreHandle, scope: &Scope, subject: &str, client: &str, role: &str) {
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
async fn opened(store: &StoreHandle, scope: &Scope) {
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
async fn delivered(store: &StoreHandle) {
    run(
        store,
        "UPDATE coordination_delivery SET state = 'delivered' WHERE state = 'pending'",
        vec![],
    )
    .await;
}

fn content(waits_for: &[&str], wanted: &str) -> RequestContent {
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
struct Sent {
    event: CoordinationEvent,
    asked: Asked,
    original: Vec<u8>,
}

impl Sent {
    fn new(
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

    fn create(scope: &Scope, request: &str, content: RequestContent) -> Self {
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
    fn step(scope: &Scope, by: &str, kind: &str, version: u64, action: Action) -> Self {
        let id = format!("{kind}-{by}-{version}");
        let what = (kind, "q", Some(version));
        Self::new(scope, (by, &id), what, Asked::Act(action))
    }

    /// Make it about another revision than the first.
    fn of_revision(&mut self, revision: u32) {
        let mut event = serde_json::to_value(&self.event).unwrap();
        *event.pointer_mut("/data/request/revision").unwrap() = json!(revision);
        self.event = serde_json::from_value(event).unwrap();
    }

    fn submission(&self) -> Submission<'_> {
        Submission {
            event: &self.event,
            asked: &self.asked,
            original: &self.original,
        }
    }
}

async fn submit(store: &StoreHandle, scope: &Scope, by: &Sender, sent: &Sent) -> Submitted {
    CoordinationRepo::submit(store, scope, by, sent.submission(), NOW)
        .await
        .unwrap()
}

async fn recorded(store: &StoreHandle, scope: &Scope, by: &str, sent: &Sent) -> WorkState {
    match submit(store, scope, &sender(by), sent).await {
        Submitted::Recorded(receipt, _) => receipt.work,
        other => panic!("not recorded: {other:?}"),
    }
}

async fn refused(store: &StoreHandle, scope: &Scope, by: &Sender, sent: &Sent) -> Denial {
    let before = counts(store).await;
    let answer = submit(store, scope, by, sent).await;
    assert_eq!(counts(store).await, before, "a refusal wrote something");
    match answer {
        Submitted::Refused(denial) => denial,
        other => panic!("not refused: {other:?}"),
    }
}

async fn ready(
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

fn found() -> Action {
    Action::Resolve(Disposition {
        accepted: BTreeSet::from([CriterionId::new("fixed").unwrap()]),
        exceptions: BTreeMap::new(),
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c01_c02_a_repeat_gets_its_receipt_and_other_bytes_are_a_conflict() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let sent = Sent::create(&scope, "q", content(&[], "a fix"));
    let Submitted::Recorded(receipt, _) = submit(&store, &scope, &sender("asker"), &sent).await
    else {
        panic!("the first is recorded");
    };
    assert_eq!((receipt.seq, receipt.version), (1, 1));
    let before = counts(&store).await;

    // Later, and after the request moved on: the receipt is the first one.
    let later = UnixSeconds::new(NOW.get() + 60);
    let by = sender("asker");
    let again = CoordinationRepo::submit(&store, &scope, &by, sent.submission(), later);
    assert_eq!(again.await.unwrap(), Submitted::Repeated(receipt.clone()));
    assert_eq!(counts(&store).await, before);

    let mut other = sent.clone();
    other.original.push(b'\n');
    let denial = refused(&store, &scope, &by, &other).await;
    assert_eq!(denial, Denial::IdentityConflict);

    // The identity is the sender's own. Somebody else who sends the same bytes
    // learns nothing of the receipt, whether by subject or by client.
    grant(&store, &scope, "other", "", "owner").await;
    let denial = refused(&store, &scope, &sender("other"), &sent).await;
    assert_eq!(denial, Denial::Contradiction { field: "actor" });
    let by = Sender {
        client: Some("cli".to_owned()),
        ..sender("asker")
    };
    let denial = refused(&store, &scope, &by, &sent).await;
    assert_eq!(denial, Denial::RequestExists);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c03_a_write_is_there_whole_or_not_at_all() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let sent = Sent::create(&scope, "q", content(&[], "a fix"));
    let before = counts(&store).await;
    // Decided, and the process ends before the commit.
    drop(ready(&store, &scope, "asker", &sent).await);
    assert_eq!(counts(&store).await, before);

    // Committed, and the process ends before the wakeup and the answer.
    let prepared = ready(&store, &scope, "asker", &sent).await;
    CoordinationRepo::commit(&store, prepared)
        .await
        .unwrap()
        .expect("it commits");
    let after = counts(&store).await;
    let grown: Vec<i64> = after.iter().zip(&before).map(|(a, b)| a - b).collect();
    assert_eq!(grown, [1, 2, 1, 1, 0, 0, 1], "{TABLES:?}");
    let again = submit(&store, &scope, &sender("asker"), &sent).await;
    assert!(matches!(again, Submitted::Repeated(_)), "{again:?}");
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c22_every_step_is_kept_and_none_implies_the_next() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let create = Sent::create(&scope, "q", content(&[], "a fix"));
    recorded(&store, &scope, "asker", &create).await;

    let first = Action::Acknowledge { recipient: 0 };
    let acknowledge = Sent::step(&scope, "a", "delivery-acknowledged", 1, first);
    let denial = refused(&store, &scope, &sender("a"), &acknowledge).await;
    assert!(matches!(denial, Denial::Rule(Refusal::Delivery { .. })));
    delivered(&store).await;
    let work = recorded(&store, &scope, "a", &acknowledge).await;
    assert_eq!(work, WorkState::Open);

    let accept = Action::Accept { recipient: 0 };
    let accept = Sent::step(&scope, "a", "work-accepted", 1, accept);
    let work = recorded(&store, &scope, "a", &accept).await;
    assert_eq!(work, WorkState::Accepted);
    // Another subject of the same repository has not accepted, and cannot report.
    let report = Sent::step(&scope, "b", "work-reported", 2, Action::Report);
    let denial = refused(&store, &scope, &sender("b"), &report).await;
    assert!(matches!(denial, Denial::Rule(Refusal::NotPermitted { .. })));
    let report = Sent::step(&scope, "a", "work-reported", 2, Action::Report);
    let work = recorded(&store, &scope, "a", &report).await;
    assert_eq!(work, WorkState::Reported);
    let resolve = Sent::step(&scope, "r", "request-resolved", 3, found());
    let work = recorded(&store, &scope, "r", &resolve).await;
    assert_eq!(work, WorkState::Resolved);

    // Closed is closed, and the executor can still say that it stopped.
    let late = Sent::step(&scope, "a", "work-reported", 4, Action::Report);
    let denial = refused(&store, &scope, &sender("a"), &late).await;
    assert!(matches!(denial, Denial::Rule(Refusal::Closed { .. })));
    let stopped = Sent::step(&scope, "a", "executor-stopped", 4, Action::Stopped);
    let work = recorded(&store, &scope, "a", &stopped).await;
    assert_eq!(work, WorkState::Resolved);
    assert_eq!(count(&store, "coordination_event").await, 6);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c06_of_two_resolvers_with_one_version_one_wins() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let create = Sent::create(&scope, "q", content(&[], "a fix"));
    recorded(&store, &scope, "asker", &create).await;
    let one = Sent::step(&scope, "r", "request-resolved", 1, found());
    let two = Sent::step(&scope, "r2", "request-resolved", 1, found());

    // Both decided on the same version. The second commit writes nothing.
    let first = ready(&store, &scope, "r", &one).await;
    let second = ready(&store, &scope, "r2", &two).await;
    assert!(
        CoordinationRepo::commit(&store, first)
            .await
            .unwrap()
            .is_some()
    );
    let before = counts(&store).await;
    assert_eq!(
        CoordinationRepo::commit(&store, second).await.unwrap(),
        None
    );
    assert_eq!(counts(&store).await, before);
    let denial = refused(&store, &scope, &sender("r2"), &two).await;
    let closed = Refusal::Closed {
        state: WorkState::Resolved,
    };
    assert_eq!(denial, Denial::Rule(closed));

    // And through the front door at the same time, on another request.
    let create = Sent::create(&scope, "p", content(&[], "a fix"));
    recorded(&store, &scope, "asker", &create).await;
    let of_p = |by: &str| {
        let what = ("request-resolved", "p", Some(1));
        Sent::new(&scope, (by, "resolve-p"), what, Asked::Act(found()))
    };
    let (one, two) = (of_p("r"), of_p("r2"));
    let (by_one, by_two) = (sender("r"), sender("r2"));
    let (one, two) = tokio::join!(
        submit(&store, &scope, &by_one, &one),
        submit(&store, &scope, &by_two, &two)
    );
    let won = |answer: &Submitted| matches!(answer, Submitted::Recorded(..));
    assert!(won(&one) != won(&two), "{one:?} {two:?}");
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c15_two_requests_cannot_come_to_wait_for_each_other_at_once() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let one = Sent::create(&scope, "q1", content(&["q2"], "a fix"));
    let two = Sent::create(&scope, "q2", content(&["q1"], "a fix"));
    // Each is fine alone, and both are decided before either is there.
    let first = ready(&store, &scope, "asker", &one).await;
    let second = ready(&store, &scope, "asker", &two).await;
    let Some(Submitted::Recorded(_, unknown)) =
        CoordinationRepo::commit(&store, first).await.unwrap()
    else {
        panic!("the first commits");
    };
    let unknown: Vec<_> = unknown.iter().map(|one| one.id.as_str()).collect();
    assert_eq!(unknown, ["q2"], "what nobody knows is said");
    assert_eq!(
        CoordinationRepo::commit(&store, second).await.unwrap(),
        None
    );
    let denial = refused(&store, &scope, &sender("asker"), &two).await;
    let path = ["q2", "q1", "q2"].map(|id| RequestId::new(id).unwrap());
    assert_eq!(
        denial,
        Denial::Rule(Refusal::Cycle {
            path: path.to_vec()
        })
    );
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_grant_taken_away_or_a_scope_erased_before_the_commit_stops_it() {
    let node = common::node().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let sent = Sent::create(&scope, "q", content(&[], "a fix"));

    // Whoever changes grants moves the head, as every write to the scope does.
    let prepared = ready(&store, &scope, "asker", &sent).await;
    run(
        &store,
        "DELETE FROM coordination_grant WHERE subject = 'asker'",
        vec![],
    )
    .await;
    run(&store, "UPDATE coordination_head SET seq = seq + 1", vec![]).await;
    assert_eq!(
        CoordinationRepo::commit(&store, prepared).await.unwrap(),
        None
    );
    let denial = refused(&store, &scope, &sender("asker"), &sent).await;
    assert_eq!(denial, Denial::NoGrant);

    grant(&store, &scope, "asker", "", "owner").await;
    let prepared = ready(&store, &scope, "asker", &sent).await;
    let authority = Authority::of(scope.owner.clone());
    Eraser::new()
        .erase_scope(&store, &node.ledger, &scope, &authority, 100, NOW)
        .await
        .unwrap();
    // Used again, and at the same number as before: only the epoch tells.
    opened(&store, &scope).await;
    run(
        &store,
        "UPDATE coordination_head SET epoch = 'second', seq = 1",
        vec![],
    )
    .await;
    assert_eq!(
        CoordinationRepo::commit(&store, prepared).await.unwrap(),
        None
    );
    assert_eq!(count(&store, "coordination_event").await, 0);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c13_another_scope_and_a_forged_name_get_nothing() {
    let node = Fixture::migrated().await;
    let (store, mine, theirs) = (node.handle(), scope("almanac"), scope("bestiary"));
    opened(&store, &mine).await;
    let create = Sent::create(&mine, "q", content(&[], "a fix"));
    recorded(&store, &mine, "asker", &create).await;

    // A scope that is not there and one without a grant answer the same.
    let by = sender("asker");
    let denial = refused(&store, &theirs, &by, &create).await;
    assert_eq!(denial, Denial::NoGrant);
    let denial = refused(&store, &mine, &sender("stranger"), &create).await;
    assert_eq!(denial, Denial::NoGrant);

    // A request of the one is not known in the other, not even to the same people.
    run(
        &store,
        "INSERT INTO coordination_head (scope_id, epoch, seq) VALUES (?1, 'x', 0)",
        vec![Value::from(&ScopeId::of(&theirs))],
    )
    .await;
    grant(&store, &theirs, "r", "", "resolver").await;
    let resolve = Sent::step(&theirs, "r", "request-resolved", 1, found());
    let denial = refused(&store, &theirs, &sender("r"), &resolve).await;
    assert_eq!(denial, Denial::UnknownRequest);
    // Nor by naming the one while asking in the other, nor under another's name.
    let resolve = Sent::step(&mine, "r", "request-resolved", 1, found());
    let denial = refused(&store, &theirs, &sender("r"), &resolve).await;
    assert_eq!(denial, Denial::Contradiction { field: "scope" });
    let resolve = Sent::step(&mine, "r", "request-resolved", 1, found());
    let denial = refused(&store, &mine, &sender("a"), &resolve).await;
    assert_eq!(denial, Denial::Contradiction { field: "actor" });

    // A personal scope holds no coordination.
    let personal = Scope::personal(common::sub("quillfeather"));
    let asked = CoordinationRepo::submit(&store, &personal, &by, create.submission(), NOW);
    assert!(asked.await.is_err());
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c21_a_grant_for_one_client_is_for_no_other() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    grant(&store, &scope, "c", "cli", "resolver").await;
    let create = Sent::create(&scope, "q", content(&[], "a fix"));
    recorded(&store, &scope, "asker", &create).await;
    let resolve = Sent::step(&scope, "c", "request-resolved", 1, found());
    let with = |client: Option<&str>| Sender {
        client: client.map(str::to_owned),
        ..sender("c")
    };
    for client in [None, Some("other")] {
        let denial = refused(&store, &scope, &with(client), &resolve).await;
        assert_eq!(denial, Denial::NoGrant, "{client:?}");
    }
    let answer = submit(&store, &scope, &with(Some("cli")), &resolve).await;
    assert!(matches!(answer, Submitted::Recorded(..)), "{answer:?}");
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_is_refused_before_the_rules_is_refused_by_name() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let by = sender("asker");

    // Nobody works for that repository here, and another scope is not here.
    for to in [
        json!({ "repository": "github.com/statecrafting/site" }),
        json!({ "repository": RAHI, "scope": "elsewhere" }),
        json!({ "repository": RAHI, "role": "resolver" }),
    ] {
        let mut value = serde_json::to_value(content(&[], "a fix")).unwrap();
        *value.get_mut("recipients").unwrap() = json!([to]);
        let sent = Sent::create(&scope, "q", serde_json::from_value(value).unwrap());
        let denial = refused(&store, &scope, &by, &sent).await;
        assert_eq!(denial, Denial::NoSuchRecipient { recipient: 0 }, "{to}");
    }

    // A credential, also when an invisible character is put inside it.
    for inside in ["", "\u{200b}"] {
        let token = format!("AKIA{inside}4QD7XZLM2VNBKTRW");
        let sent = Sent::create(&scope, "q", content(&[], &format!("use {token}")));
        let denial = refused(&store, &scope, &by, &sent).await;
        assert!(matches!(denial, Denial::Withheld { .. }), "{denial:?}");
        assert!(!denial.to_string().contains("AKIA"));
    }

    // What it takes up again has to be closed.
    let mut value = serde_json::to_value(content(&[], "a fix")).unwrap();
    value
        .as_object_mut()
        .unwrap()
        .insert("follows".to_owned(), json!({ "id": "p", "revision": 1 }));
    let sent = Sent::create(&scope, "q", serde_json::from_value(value).unwrap());
    let denial = refused(&store, &scope, &by, &sent).await;
    assert_eq!(denial, Denial::Contradiction { field: "follows" });

    let mut sent = Sent::create(&scope, "q", content(&[], "a fix"));
    sent.original = vec![b' '; aicortex_store::coordination_repo::MAX_ORIGINAL_BYTES + 1];
    let denial = refused(&store, &scope, &by, &sent).await;
    assert!(matches!(denial, Denial::Limit { .. }), "{denial:?}");

    // The scope is full of requests that nobody closed.
    let most = i64::from(aicortex_store::coordination_repo::MAX_OPEN_REQUESTS);
    run(
        &store,
        "WITH RECURSIVE n (i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?2)
         INSERT INTO coordination_request (scope_id, request_id, revision, version, conversation,
             created_by, work, stopped, content, created, changed)
         SELECT ?1, 'full-' || i, 1, 1, 'c', 'asker', 'open', 0, 'o', 1, 1 FROM n",
        vec![Value::from(&ScopeId::of(&scope)), Value::Integer(most)],
    )
    .await;
    let sent = Sent::create(&scope, "q", content(&[], "a fix"));
    let denial = refused(&store, &scope, &by, &sent).await;
    assert!(matches!(denial, Denial::Limit { most: 1_000, .. }));
    assert!(!denial.is_retryable());
    run(
        &store,
        "UPDATE coordination_request SET work = 'cancelled' WHERE request_id = 'full-1'",
        vec![],
    )
    .await;
    recorded(&store, &scope, "asker", &sent).await;
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_scope_that_is_written_to_all_the_time_says_so() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let writer = store.clone();
    let others = tokio::spawn(async move {
        loop {
            run(
                &writer,
                "UPDATE coordination_head SET seq = seq + 1",
                vec![],
            )
            .await;
        }
    });
    // One of these meets another writer at every attempt. Any that does not is
    // recorded: nothing in between.
    let mut turned_away = None;
    for n in 0..100 {
        let sent = Sent::create(&scope, &format!("q{n}"), content(&[], "a fix"));
        match submit(&store, &scope, &sender("asker"), &sent).await {
            Submitted::Recorded(..) => {}
            Submitted::Refused(Denial::Busy) => {
                turned_away = Some(sent);
                break;
            }
            other => panic!("{other:?}"),
        }
    }
    others.abort();
    let _ = others.await;
    let sent = turned_away.expect("no submission met a writer at every attempt");
    assert!(Denial::Busy.is_retryable());
    // It left nothing, and the same submission goes through afterwards.
    recorded(&store, &scope, "asker", &sent).await;
    node.shutdown().await;
}

fn key(subject: &str, role: CoordinationRole) -> GrantKey {
    GrantKey {
        subject: Sub::new(subject),
        client: None,
        role,
        repository: (role == CoordinationRole::Recipient).then(|| RAHI.to_owned()),
    }
}

/// The owner of the scope, as a person.
fn head_of(scope: &Scope) -> Sender {
    sender(scope.owner.as_str())
}

async fn let_in(store: &StoreHandle, scope: &Scope, key: &GrantKey, may_cancel: bool) {
    let by = head_of(scope);
    let done = CoordinationGrants::grant(store, scope, &by, key, may_cancel, NOW).await;
    assert_eq!(done.unwrap(), GrantChange::Changed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_owner_of_the_scope_grants_and_only_as_a_person() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    let owner = key("asker", CoordinationRole::Owner);
    let resolver = key("asker", CoordinationRole::Resolver);
    let program = Sender {
        interactive: false,
        ..head_of(&scope)
    };
    for before in [false, true] {
        if before {
            let_in(&store, &scope, &owner, true).await;
        }
        let grants = count(&store, "coordination_grant").await;
        // Not a program that signs in as the owner, not a stranger, and not one who
        // has the owner's part in the requests and may cancel them.
        for by in [program.clone(), sender("stranger"), sender("asker")] {
            let changes = [
                CoordinationGrants::grant(&store, &scope, &by, &resolver, false, NOW).await,
                CoordinationGrants::revoke(&store, &scope, &by, &owner, NOW).await,
            ];
            for change in changes {
                let change = change.unwrap();
                let GrantChange::Refused(Denial::Rule(refusal)) = &change else {
                    panic!("{by:?}: {change:?}");
                };
                assert_eq!(*refusal == Refusal::NeedsPerson, by == program);
            }
        }
        assert_eq!(count(&store, "coordination_grant").await, grants);
        assert_eq!(count(&store, "decision_outbox").await, grants);
    }
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_to_the_grants_is_recorded_once_and_stops_what_was_decided_before() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    let by = head_of(&scope);
    let owner = key("asker", CoordinationRole::Owner);
    let_in(&store, &scope, &owner, false).await;
    let again = CoordinationGrants::grant(&store, &scope, &by, &owner, false, NOW).await;
    assert_eq!(again.unwrap(), GrantChange::Unchanged);
    let_in(
        &store,
        &scope,
        &key("a", CoordinationRole::Recipient),
        false,
    )
    .await;
    assert_eq!(count(&store, "decision_outbox").await, 2);

    let sent = Sent::create(&scope, "q", content(&[], "a fix"));
    let prepared = ready(&store, &scope, "asker", &sent).await;
    for expected in [GrantChange::Changed, GrantChange::Unchanged] {
        let gone = CoordinationGrants::revoke(&store, &scope, &by, &owner, NOW).await;
        assert_eq!(gone.unwrap(), expected);
    }
    let late = CoordinationRepo::commit(&store, prepared).await.unwrap();
    assert_eq!(late, None);
    let denial = refused(&store, &scope, &sender("asker"), &sent).await;
    assert_eq!(denial, Denial::NoGrant);

    // The chain cannot be erased, so it names no repository and no client.
    #[derive(serde::Deserialize)]
    struct Row {
        decision: String,
    }
    let rows: Vec<Row> = store
        .query_consistent(
            "SELECT decision FROM decision_outbox ORDER BY rowid",
            vec![],
        )
        .await
        .unwrap();
    let codes: Vec<_> = rows
        .iter()
        .map(|row| {
            assert!(!row.decision.contains(RAHI), "{}", row.decision);
            let read: serde_json::Value = serde_json::from_str(&row.decision).unwrap();
            read.pointer("/payload/reason_code").cloned().unwrap()
        })
        .collect();
    let codes = serde_json::to_value(codes).unwrap();
    assert_eq!(
        codes,
        json!([
            "coordination_grant",
            "coordination_grant",
            "coordination_revoke"
        ])
    );
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_grant_that_names_nobody_or_is_one_too_many_is_refused() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    let by = head_of(&scope);
    let recipient = key("a", CoordinationRole::Recipient);
    let field = |field| Denial::Contradiction { field };
    for (wrong, expected) in [
        (
            GrantKey {
                repository: None,
                ..recipient.clone()
            },
            field("repository"),
        ),
        (
            GrantKey {
                role: CoordinationRole::Resolver,
                ..recipient.clone()
            },
            field("repository"),
        ),
        (
            GrantKey {
                client: Some(" ".to_owned()),
                ..recipient.clone()
            },
            field("client"),
        ),
        (key("", CoordinationRole::Owner), field("subject")),
    ] {
        let done = CoordinationGrants::grant(&store, &scope, &by, &wrong, false, NOW).await;
        assert_eq!(done.unwrap(), GrantChange::Refused(expected), "{wrong:?}");
    }
    assert_eq!(count(&store, "coordination_head").await, 0);

    let_in(&store, &scope, &recipient, false).await;
    run(
        &store,
        "WITH RECURSIVE n (i) AS (SELECT 2 UNION ALL SELECT i + 1 FROM n WHERE i < ?2)
         INSERT INTO coordination_grant (scope_id, subject, client, role, repository, may_cancel,
             granted_by, granted) SELECT ?1, 'n' || i, '', 'resolver', '', 0, 'x', 1 FROM n",
        vec![
            Value::from(&ScopeId::of(&scope)),
            Value::from(aicortex_store::coordination_grants::MAX_GRANTS),
        ],
    )
    .await;
    let more = key("b", CoordinationRole::Recipient);
    let done = CoordinationGrants::grant(&store, &scope, &by, &more, false, NOW).await;
    let full = Denial::Limit {
        what: "grants",
        most: 256,
    };
    assert_eq!(done.unwrap(), GrantChange::Refused(full));
    // One that is there can still be changed, and taking one away makes room.
    let_in(&store, &scope, &recipient, true).await;
    let gone = CoordinationGrants::revoke(&store, &scope, &by, &recipient, NOW).await;
    assert_eq!(gone.unwrap(), GrantChange::Changed);
    let_in(&store, &scope, &more, false).await;
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn who_created_a_request_owns_it_and_the_scopes_owner_may_cancel_it() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    grant(&store, &scope, "other", "", "owner").await;
    let create = Sent::create(&scope, "q", content(&[], "a fix"));
    recorded(&store, &scope, "asker", &create).await;

    let revise = |by: &str| {
        let again = Action::Revise(Box::new(content(&[], "another fix")));
        Sent::step(&scope, by, "request-revised", 1, again)
    };
    let cancel = |by: &str| Sent::step(&scope, by, "request-cancelled", 1, Action::Cancel);
    let not_permitted =
        |denial: &Denial| matches!(denial, Denial::Rule(Refusal::NotPermitted { .. }));
    // Another who has the owner's part does not own this one.
    for sent in [revise("other"), cancel("other")] {
        let denial = refused(&store, &scope, &sender("other"), &sent).await;
        assert!(not_permitted(&denial), "{denial:?}");
    }
    // Nor does the creator once that part is gone, whatever else it has.
    grant(&store, &scope, "asker", "", "resolver").await;
    let (by, gone) = (head_of(&scope), key("asker", CoordinationRole::Owner));
    let gone = CoordinationGrants::revoke(&store, &scope, &by, &gone, NOW).await;
    assert_eq!(gone.unwrap(), GrantChange::Changed);
    for sent in [revise("asker"), cancel("asker")] {
        let denial = refused(&store, &scope, &sender("asker"), &sent).await;
        assert!(not_permitted(&denial), "{denial:?}");
    }

    // The owner of the scope has no grant: it cancels, as a person, and no more.
    let owner = scope.owner.as_str();
    let denial = refused(&store, &scope, &head_of(&scope), &revise(owner)).await;
    assert!(not_permitted(&denial), "{denial:?}");
    let program = Sender {
        interactive: false,
        ..head_of(&scope)
    };
    let denial = refused(&store, &scope, &program, &cancel(owner)).await;
    assert_eq!(denial, Denial::NoGrant);
    let work = recorded(&store, &scope, owner, &cancel(owner)).await;
    assert_eq!(work, WorkState::Cancelled);

    // Leave to cancel, given with a grant, is enough as well.
    let create = Sent::create(&scope, "p", content(&[], "a fix"));
    let_in(
        &store,
        &scope,
        &key("asker", CoordinationRole::Owner),
        false,
    )
    .await;
    recorded(&store, &scope, "asker", &create).await;
    let_in(&store, &scope, &key("b", CoordinationRole::Recipient), true).await;
    let what = ("request-cancelled", "p", Some(1));
    let sent = Sent::new(&scope, ("b", "cancel-p"), what, Asked::Act(Action::Cancel));
    let work = recorded(&store, &scope, "b", &sent).await;
    assert_eq!(work, WorkState::Cancelled);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c05_a_revision_starts_over_and_keeps_what_the_one_before_asked() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let create = Sent::create(&scope, "q", content(&["p", "z"], "a fix"));
    recorded(&store, &scope, "asker", &create).await;
    delivered(&store).await;
    let first = Action::Acknowledge { recipient: 0 };
    let first = Sent::step(&scope, "a", "delivery-acknowledged", 1, first);
    recorded(&store, &scope, "a", &first).await;
    let accept = Action::Accept { recipient: 0 };
    let accept = Sent::step(&scope, "a", "work-accepted", 1, accept);
    recorded(&store, &scope, "a", &accept).await;

    // It keeps one of the two that it waited for.
    let again = Action::Revise(Box::new(content(&["p"], "another fix")));
    let revise = Sent::step(&scope, "asker", "request-revised", 2, again);
    let answer = submit(&store, &scope, &sender("asker"), &revise).await;
    let Submitted::Recorded(receipt, unknown) = answer else {
        panic!("{answer:?}");
    };
    assert_eq!((receipt.request.revision.get(), receipt.version), (2, 3));
    assert_eq!((receipt.work, unknown.len()), (WorkState::Open, 1));
    assert_eq!(count(&store, "coordination_dependency").await, 1);

    #[derive(Debug, PartialEq, serde::Deserialize)]
    struct Row {
        work: String,
        waits_for: i64,
        delivery: String,
    }
    let rows: Vec<Row> = store
        .query_consistent(
            "SELECT r.work, d.state AS delivery,
                 json_array_length(CAST(o.bytes AS TEXT), '$.dependencies') AS waits_for
             FROM coordination_request r
             JOIN coordination_object o ON o.scope_id = r.scope_id AND o.object_id = r.content
             JOIN coordination_delivery d ON d.scope_id = r.scope_id
                 AND d.request_id = r.request_id AND d.revision = r.revision
             ORDER BY r.revision",
            vec![],
        )
        .await
        .unwrap();
    let row = |work: &str, waits_for, delivery: &str| Row {
        work: work.to_owned(),
        waits_for,
        delivery: delivery.to_owned(),
    };
    let expected = [
        row("superseded", 2, "acknowledged"),
        row("open", 1, "pending"),
    ];
    assert_eq!(rows, expected);

    // A late report is about the old revision and moves nothing. That the executor
    // of the old one stopped is still taken down.
    let late = Sent::step(&scope, "a", "work-reported", 2, Action::Report);
    let denial = refused(&store, &scope, &sender("a"), &late).await;
    assert!(matches!(
        denial,
        Denial::Rule(Refusal::OtherRevision { current }) if current.revision.get() == 2
    ));
    let stopped = Sent::step(&scope, "a", "executor-stopped", 2, Action::Stopped);
    let work = recorded(&store, &scope, "a", &stopped).await;
    assert_eq!(work, WorkState::Superseded);

    // A revision can close a circle, and is refused then.
    let create = Sent::create(&scope, "p", content(&["q"], "a fix"));
    let denial = refused(&store, &scope, &sender("asker"), &create).await;
    assert!(matches!(denial, Denial::Rule(Refusal::Cycle { .. })));
    let create = Sent::create(&scope, "s", content(&["q"], "a fix"));
    recorded(&store, &scope, "asker", &create).await;
    let around = Asked::Act(Action::Revise(Box::new(content(&["s"], "a fix"))));
    let what = ("request-revised", "q", Some(3));
    let mut around = Sent::new(&scope, ("asker", "around"), what, around);
    around.of_revision(2);
    let denial = refused(&store, &scope, &sender("asker"), &around).await;
    assert!(matches!(denial, Denial::Rule(Refusal::Cycle { .. })));
    node.shutdown().await;
}
