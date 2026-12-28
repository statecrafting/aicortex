//! Requests in a store that others write to at the same time (spec 045 B-2 to
//! B-5, D-24). The scenario numbers are those of
//! `specs/045-durable-coordination-protocol/fixtures/scenarios.md`.
//!
//! No code grants anything or delivers anything yet, so the tests write those rows
//! themselves.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::collections::{BTreeMap, BTreeSet};

use aicortex_store::{
    Action, Asked, Authority, CoordinationRepo, Decided, Denial, Disposition, Eraser, Refusal,
    ScopeId, Sender, Submission, Submitted,
};
use aicortex_types::{
    CoordinationEvent, CriterionId, ProjectKey, RequestContent, RequestId, Scope, WorkState,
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn leave_to_cancel_cancels_and_nobody_revises_yet() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let create = Sent::create(&scope, "q", content(&["p"], "a fix"));
    recorded(&store, &scope, "asker", &create).await;
    assert_eq!(count(&store, "coordination_dependency").await, 1);

    let again = Action::Revise(Box::new(content(&[], "another fix")));
    let revise = Sent::step(&scope, "asker", "request-revised", 1, again);
    let denial = refused(&store, &scope, &sender("asker"), &revise).await;
    assert!(matches!(denial, Denial::Rule(Refusal::NotPermitted { .. })));

    let cancel = Sent::step(&scope, "b", "request-cancelled", 1, Action::Cancel);
    let denial = refused(&store, &scope, &sender("b"), &cancel).await;
    assert!(matches!(denial, Denial::Rule(Refusal::NotPermitted { .. })));
    run(
        &store,
        "UPDATE coordination_grant SET may_cancel = 1 WHERE subject = 'b'",
        vec![],
    )
    .await;
    let work = recorded(&store, &scope, "b", &cancel).await;
    assert_eq!(work, WorkState::Cancelled);
    // What is closed waits for nothing.
    assert_eq!(count(&store, "coordination_dependency").await, 0);
    node.shutdown().await;
}
