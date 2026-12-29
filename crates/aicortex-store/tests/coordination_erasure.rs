//! What is left of a request whose texts were erased (spec 045 B-11, D-30, C14).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;
mod coordination_support;

use std::collections::{BTreeMap, BTreeSet};

use aicortex_store::{
    Action, Asked, CoordinationEraser, CoordinationReader, CoordinationRepo, Denial, Disposition,
    Presence, Read, Refusal, RequestErasure, Sender, Submitted,
};
use aicortex_types::{
    CoordinationKind, CriterionId, RequestContent, RequestId, RequestRef, Scope, WorkState,
};
use coordination_support::*;
use rahi_store::{StoreHandle, Value};
use rahi_types::UnixSeconds;
use serde::Deserialize;

const LATER: UnixSeconds = UnixSeconds::new(NOW.get() + 600);

fn owner(scope: &Scope) -> Sender {
    Sender {
        subject: scope.owner.clone(),
        client: None,
        presence: Presence::Person,
    }
}

async fn erase(store: &StoreHandle, scope: &Scope, by: &Sender, id: &str) -> RequestErasure {
    let id = RequestId::new(id).unwrap();
    CoordinationEraser::erase(store, scope, by, &id, LATER)
        .await
        .unwrap()
}

async fn fetch(
    store: &StoreHandle,
    scope: &Scope,
    by: &str,
    id: &str,
) -> Read<aicortex_store::Fetched> {
    let request = RequestRef {
        id: RequestId::new(id).unwrap(),
        revision: 1.try_into().unwrap(),
    };
    CoordinationReader::fetch(store, scope, &sender(by), &request, NOW)
        .await
        .unwrap()
}

fn found<T: std::fmt::Debug>(read: Read<T>) -> T {
    match read {
        Read::Found(found) => found,
        other => panic!("not found: {other:?}"),
    }
}

/// Every table and column that holds any of `wanted`. It takes them from the
/// schema, so that a copy or an index that is added later is looked in too.
async fn holders(store: &StoreHandle, wanted: &[Vec<u8>]) -> BTreeSet<String> {
    #[derive(Deserialize)]
    struct Column {
        owner: String,
        name: String,
    }
    #[derive(Deserialize)]
    struct Count {
        count: i64,
    }
    let columns: Vec<Column> = store
        .query_consistent(
            "SELECT m.name AS owner, c.name AS name
             FROM sqlite_master m JOIN pragma_table_info(m.name) c WHERE m.type = 'table'",
            vec![],
        )
        .await
        .unwrap();
    assert!(columns.len() > 200, "the schema was not read");
    let mut holders = BTreeSet::new();
    for Column { owner, name } in columns {
        let any: Vec<String> = (1..=wanted.len())
            .map(|n| format!("instr(CAST(\"{name}\" AS BLOB), ?{n}) > 0"))
            .collect();
        let sql = format!(
            "SELECT COUNT(*) AS count FROM \"{owner}\" WHERE {}",
            any.join(" OR ")
        );
        let with = wanted
            .iter()
            .map(|one| Value::from(one.as_slice()))
            .collect();
        let rows: Vec<Count> = store.query_consistent(sql, with).await.unwrap();
        if rows.first().unwrap().count > 0 {
            holders.insert(format!("{owner}.{name}"));
        }
    }
    holders
}

/// The digests of every text that the scope holds, as text and as bytes.
async fn digests(store: &StoreHandle) -> Vec<Vec<u8>> {
    #[derive(Deserialize)]
    struct Digest {
        digest: String,
    }
    let rows: Vec<Digest> = store
        .query_consistent("SELECT digest FROM coordination_object", vec![])
        .await
        .unwrap();
    let mut all = Vec::new();
    for Digest { digest } in rows {
        let raw = (0..digest.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(digest.get(at..at + 2).unwrap(), 16).unwrap())
            .collect();
        all.extend([digest.into_bytes(), raw]);
    }
    all
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c14_neither_a_text_nor_its_digest_is_left_in_any_table() {
    let node = common::node().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let texts = ["vellichor", "marmalade", "petrichor"];
    let create = Sent::create(&scope, "q", content(&[], "a vellichor"));
    recorded(&store, &scope, "asker", &create).await;
    let revise = Action::Revise(Box::new(content(&[], "a marmalade")));
    let revise = Sent::step(&scope, "asker", "request-revised", 1, revise);
    recorded(&store, &scope, "asker", &revise).await;
    let but = BTreeMap::from([(CriterionId::new("fixed").unwrap(), "petrichor".to_owned())]);
    let resolve = Action::Resolve(Disposition {
        accepted: BTreeSet::new(),
        exceptions: but,
    });
    let mut resolve = Sent::step(&scope, "r", "request-resolved", 2, resolve);
    resolve.of_revision(2);
    recorded(&store, &scope, "r", &resolve).await;

    let mut wanted = digests(&store).await;
    // Two revisions, one resolution, and the bytes of three events.
    assert_eq!(wanted.len(), 12);
    wanted.extend(texts.map(|text| text.as_bytes().to_vec()));
    let before = holders(&store, &wanted).await;
    let expected = ["bytes", "digest"].map(|name| format!("coordination_object.{name}"));
    assert_eq!(before, BTreeSet::from(expected), "each is in one place");

    // Another request of the scope keeps what it says.
    let other = Sent::create(&scope, "p", content(&[], "a fix"));
    recorded(&store, &scope, "asker", &other).await;
    let done = erase(&store, &scope, &owner(&scope), "q").await;
    assert_eq!(done, RequestErasure::Erased { cancelled: false });
    assert_eq!(holders(&store, &wanted).await, BTreeSet::new());
    let other = found(fetch(&store, &scope, "a", "p").await);
    assert_eq!(other.content, content(&[], "a fix"));

    // Who did what and when stays, and so does how it ended.
    assert_eq!(count(&store, "coordination_event").await, 5);
    let again = erase(&store, &scope, &owner(&scope), "q").await;
    assert_eq!(again, RequestErasure::Unchanged);
    assert_eq!(count(&store, "coordination_event").await, 5);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c14_an_open_request_is_cancelled_and_everyone_is_told() {
    let node = common::node().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let a = sender("a");
    let start = CoordinationReader::snapshot(&store, &scope, &a, "main").await;
    let start = found(start.unwrap()).position;
    let create = Sent::create(&scope, "q", content(&[], "a vellichor"));
    recorded(&store, &scope, "asker", &create).await;
    let waits = Sent::create(&scope, "w", content(&["q"], "a fix"));
    recorded(&store, &scope, "asker", &waits).await;
    found(fetch(&store, &scope, "a", "q").await);

    // Only the owner of the scope, and only as a person.
    let needs_person = RequestErasure::Refused(Denial::Rule(Refusal::NeedsPerson));
    for presence in [Presence::Program, Presence::SignedIn] {
        let client = Sender {
            presence,
            ..owner(&scope)
        };
        assert_eq!(erase(&store, &scope, &client, "q").await, needs_person);
    }
    let refused_to = erase(&store, &scope, &sender("asker"), "q").await;
    assert!(
        matches!(
            refused_to,
            RequestErasure::Refused(Denial::Rule(Refusal::NotPermitted { .. }))
        ),
        "{refused_to:?}"
    );
    let unknown = RequestErasure::Refused(Denial::UnknownRequest);
    let by = owner(&scope);
    assert_eq!(erase(&store, &scope, &by, "none").await, unknown);

    // A step that was decided before the erasure does not commit after it.
    let acknowledge = Action::Acknowledge { recipient: 0 };
    let acknowledge = Sent::step(&scope, "a", "delivery-acknowledged", 1, acknowledge);
    let step = ready(&store, &scope, "a", &acknowledge).await;
    let done = erase(&store, &scope, &by, "q").await;
    assert_eq!(done, RequestErasure::Erased { cancelled: true });
    assert_eq!(CoordinationRepo::commit(&store, step).await.unwrap(), None);

    // A consumer that was away is told, and gets no text.
    let page = CoordinationReader::changes(&store, &scope, &a, "main", Some(&start), 100).await;
    let page = found(page.unwrap());
    let last = page.changes.last().unwrap();
    assert_eq!(last.kind, CoordinationKind::ContentErased);
    assert_eq!(last.work, Some(WorkState::Cancelled));
    assert_eq!(last.version, Some(2));
    assert_eq!(last.request.as_ref().unwrap().id.as_str(), "q");
    let erased = Read::Refused(Denial::Erased);
    assert_eq!(fetch(&store, &scope, "a", "q").await, erased);
    let none = Read::Refused(Denial::NoGrant);
    assert_eq!(fetch(&store, &scope, "nobody", "q").await, none);
    let left = CoordinationReader::snapshot(&store, &scope, &a, "main").await;
    let left = found(left.unwrap()).requests;
    assert_eq!(left.len(), 1);
    assert_eq!(left.first().unwrap().request.id.as_str(), "w");

    // Neither a repeat nor another step nor the same id brings it back.
    let other = Sent::create(&scope, "q", content(&[], "something else"));
    for (by, sent) in [("asker", &create), ("a", &acknowledge), ("asker", &other)] {
        let denial = refused(&store, &scope, &sender(by), sent).await;
        assert_eq!(denial, Denial::Erased);
    }
    // The source and id of an event that lost its bytes are not free again.
    let what = ("request-created", "n", None);
    let again = Asked::Create(Box::new(content(&[], "a fix")));
    let again = Sent::new(&scope, ("asker", "create-q"), what, again);
    let denial = refused(&store, &scope, &sender("asker"), &again).await;
    assert_eq!(denial, Denial::IdentityConflict);

    // A request may still follow it: that asks only whether it is closed.
    let mut follows = serde_json::to_value(content(&[], "a fix")).unwrap();
    let before = serde_json::json!({ "id": "q", "revision": 1 });
    follows
        .as_object_mut()
        .unwrap()
        .insert("follows".to_owned(), before);
    let follows: RequestContent = serde_json::from_value(follows).unwrap();
    let follows = Sent::create(&scope, "f", follows);
    recorded(&store, &scope, "asker", &follows).await;

    // The chain is told that something was erased, and not what.
    #[derive(Deserialize)]
    struct Staged {
        said: String,
    }
    let staged: Vec<Staged> = store
        .query_consistent(
            "SELECT CAST(decision AS TEXT) AS said FROM decision_outbox
             WHERE CAST(decision AS TEXT) LIKE '%coordination_erase%'",
            vec![],
        )
        .await
        .unwrap();
    assert_eq!(staged.len(), 1);
    let said: serde_json::Value = serde_json::from_str(&staged.first().unwrap().said).unwrap();
    let payload = said.get("payload").unwrap().as_object().unwrap();
    let keys: BTreeSet<&str> = payload.keys().map(String::as_str).collect();
    assert_eq!(keys, BTreeSet::from(["cancelled", "reason_code", "scope"]));
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_erasure_holds_against_whoever_reads_or_writes_meanwhile() {
    let node = common::node().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let by = owner(&scope);
    for n in 0..8 {
        let id = format!("q{n}");
        let create = Sent::create(&scope, &id, content(&[], "a vellichor"));
        recorded(&store, &scope, "asker", &create).await;
        let what = ("request-cancelled", id.as_str(), Some(1));
        let cancel = Asked::Act(Action::Cancel);
        let cancel = Sent::new(&scope, ("asker", &format!("cancel-{id}")), what, cancel);
        let asker = sender("asker");
        let (done, text, step) = tokio::join!(
            erase(&store, &scope, &by, &id),
            fetch(&store, &scope, "a", &id),
            submit(&store, &scope, &asker, &cancel)
        );
        // Whichever was first, one of the two closed it.
        match (done, step) {
            (RequestErasure::Erased { cancelled: false }, Submitted::Recorded(..))
            | (RequestErasure::Erased { cancelled: true }, Submitted::Refused(Denial::Erased)) => {}
            other => panic!("{other:?}"),
        }
        match text {
            Read::Found(text) => assert_eq!(text.content, content(&[], "a vellichor")),
            other => assert_eq!(other, Read::Refused(Denial::Erased)),
        }
        let after = fetch(&store, &scope, "a", &id).await;
        assert_eq!(after, Read::Refused(Denial::Erased));
    }
    assert_eq!(count(&store, "coordination_object").await, 0);

    // One whose events were removed before can still be erased.
    let create = Sent::create(&scope, "old", content(&[], "a vellichor"));
    recorded(&store, &scope, "asker", &create).await;
    let what = ("request-cancelled", "old", Some(1));
    let cancel = Asked::Act(Action::Cancel);
    let cancel = Sent::new(&scope, ("asker", "cancel-old"), what, cancel);
    recorded(&store, &scope, "asker", &cancel).await;
    let pruned = CoordinationReader::prune(&store, &scope, LATER).await;
    assert!(pruned.unwrap() >= 2);
    assert_eq!(count(&store, "coordination_object").await, 1);
    let done = erase(&store, &scope, &by, "old").await;
    assert_eq!(done, RequestErasure::Erased { cancelled: false });
    assert_eq!(count(&store, "coordination_object").await, 0);
    node.shutdown().await;
}
