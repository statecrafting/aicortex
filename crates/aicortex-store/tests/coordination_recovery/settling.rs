//! Correcting what one said and settling what several say (spec 045 B-7, B-11, D-42).

use std::collections::BTreeSet;

use aicortex_store::coordination_findings::{Weighed, standing_settled};
use aicortex_store::{
    CoordinationEraser, CoordinationFindings, CoordinationReports, Denial, Known, Presence, Read,
    Refusal, Reported, Sender, Settling, Standing,
};
use aicortex_types::coordination_finding::{Aspect, Finding, UNKNOWN};
use aicortex_types::{CoordinationEvent, RequestId, Scope};
use rahi_store::{StoreHandle, Value};
use serde_json::json;

use super::{
    common::{Fixture, three_nodes},
    coordination_support::*,
    findings::{HEAD, found, keep, known, pull, seen, send, values},
};

fn spec(value: &str) -> Finding {
    found(Aspect::SpecStatus, value, Some(HEAD))
}

/// The same observation as a correction of the reports of `by` that are named.
fn corrects(mut sent: Sent, by: &str, named: &[&str]) -> Sent {
    let mut event = serde_json::to_value(&sent.event).unwrap();
    let source = event.pointer("/source").unwrap().clone();
    let named: Vec<_> = named
        .iter()
        .map(|id| json!({ "source": source, "id": id }))
        .collect();
    *event.pointer_mut("/type").unwrap() = json!("aicortex.coordination.observation-corrected.v1");
    let data = event.pointer_mut("/data").unwrap().as_object_mut().unwrap();
    data.insert("kind".to_owned(), json!("observation-corrected"));
    data.insert("supersedes".to_owned(), json!(named));
    data.insert("actor".to_owned(), json!(by));
    sent.original = serde_json::to_vec(&json!({ "event": event })).unwrap();
    sent.event = serde_json::from_value::<CoordinationEvent>(event).unwrap();
    sent
}

/// A decision of `r` in the order of its id: which report is kept of those it saw.
pub struct Decision {
    pub sent: Sent,
    keep: Option<u64>,
    saw: BTreeSet<u64>,
}

pub fn decision(scope: &Scope, id: &str, keep: u64, saw: &[u64], loses: &str) -> Decision {
    Decision {
        sent: corrects(seen(scope, ("r", id), 50, None), "r", &[loses]),
        keep: Some(keep),
        saw: saw.iter().copied().collect(),
    }
}

pub async fn settle(
    store: &StoreHandle,
    scope: &Scope,
    by: &Sender,
    what: &Decision,
) -> Read<Reported> {
    let settling = Settling {
        event: &what.sent.event,
        like: &spec(UNKNOWN),
        keep: what.keep,
        saw: &what.saw,
        reason: "the file says so",
        original: &what.sent.original,
    };
    CoordinationReports::settle(store, scope, by, settling, NOW)
        .await
        .unwrap()
}

/// `r` says draft and `a` says approved of one commit, each about a request or none.
pub async fn conflict(store: &StoreHandle, scope: &Scope, about: Option<&str>) -> (u64, u64) {
    let sent = seen(scope, ("r", "draft"), 10, None);
    let draft = keep(store, scope, "r", &sent, spec("draft")).await;
    let sent = seen(scope, ("a", "approved"), 20, about);
    (
        draft,
        keep(store, scope, "a", &sent, spec("approved")).await,
    )
}

async fn only(store: &StoreHandle, scope: &Scope, by: &str) -> Known {
    let mut all = known(store, scope, &sender(by)).await;
    assert_eq!(all.len(), 1);
    all.pop().unwrap()
}

async fn history(store: &StoreHandle, scope: &Scope, like: &Finding) -> Vec<Standing> {
    match CoordinationFindings::history(store, scope, &sender("r"), like, 0, 100).await {
        Ok(Read::Found(all)) => all,
        other => panic!("not read: {other:?}"),
    }
}

/// A settlement leaves the kept one, and what comes later is weighed against it.
#[test]
fn the_rule_after_a_settlement() {
    let one = |value: &str, observed| Weighed {
        aspect: Aspect::SpecStatus,
        value: value.to_owned(),
        observed,
        admitted: false,
    };
    let all = [one("draft", 1), one("approved", 2), one("approved", 3)];
    for (all, settled, expected) in [
        (&all[..2], &[(2, Some(0))][..], &[0][..]),
        (&all[..], &[(2, Some(0))], &[0, 2]),
        (&all[..], &[(2, None)], &[2]),
        (&all[..], &[(3, None)], &[]),
        (&all[..], &[(2, Some(1))], &[2]),
        (&all[..], &[(2, Some(0)), (3, Some(2))], &[2]),
    ] {
        let stand: Vec<_> = standing_settled(all, settled).into_iter().collect();
        assert_eq!(stand, expected, "{settled:?}");
    }
}

/// A sender takes back what it said, whenever that was seen, and nobody else's word.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sender_corrects_its_own_report() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let sent = seen(&scope, ("r", "1"), 30, None);
    let wrong = keep(&store, &scope, "r", &sent, pull("merged")).await;
    // Seen earlier than what it corrects, and it stands all the same.
    let sent = corrects(seen(&scope, ("r", "2"), 20, None), "r", &["1"]);
    keep(&store, &scope, "r", &sent, pull("open")).await;
    assert_eq!(values(&store, &scope, "r").await, ["open"]);
    let all = history(&store, &scope, &pull(UNKNOWN)).await;
    let told: Vec<_> = all.iter().map(|one| (one.report, one.corrected)).collect();
    assert_eq!(told, [(wrong + 1, false), (wrong, true)]);

    // One of somebody else and one that is not there are the same to the sender.
    let before = count(&store, "coordination_event").await;
    for (id, named) in [("3", ["1"]), ("4", ["none"])] {
        let sent = corrects(seen(&scope, ("a", id), 40, None), "a", &named);
        let answer = send(&store, &scope, "a", &sent, &[pull("closed")]).await;
        let field = "supersedes";
        assert_eq!(answer, Read::Refused(Denial::Contradiction { field }));
    }
    assert_eq!(count(&store, "coordination_event").await, before);
    node.shutdown().await;
}

/// The sender of one half of a conflict ends it by taking that half back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_correction_ends_a_conflict_and_an_erasure_brings_it_back() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let create = Sent::create(&scope, "p", content(&[], "a fix"));
    recorded(&store, &scope, "asker", &create).await;
    conflict(&store, &scope, None).await;
    assert!(only(&store, &scope, "r").await.is_conflict());
    let sent = corrects(seen(&scope, ("r", "2"), 40, Some("p")), "r", &["draft"]);
    keep(&store, &scope, "r", &sent, spec("approved")).await;
    assert_eq!(values(&store, &scope, "r").await, ["approved"]);
    // What is erased is as if it had never come, and so is what it took back.
    erase(&store, &scope).await;
    assert_eq!(values(&store, &scope, "r").await, ["draft", "approved"]);
    let all = history(&store, &scope, &spec(UNKNOWN)).await;
    assert!(all.iter().all(|one| !one.corrected));
    node.shutdown().await;
}

async fn erase(store: &StoreHandle, scope: &Scope) {
    let request = RequestId::new("p").unwrap();
    CoordinationEraser::erase(store, scope, &sender(scope.owner.as_str()), &request, NOW)
        .await
        .unwrap();
}

/// A resolver settles, once, and the settlement is shown with what it kept and why.
/// The value that lost opens the conflict again when it is reported again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_resolver_settles_and_a_later_report_opens_it_again() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let (draft, approved) = conflict(&store, &scope, None).await;
    let what = decision(&scope, "s", approved, &[draft, approved], "draft");
    for repeated in [false, true] {
        let Read::Found(done) = settle(&store, &scope, &sender("r"), &what).await else {
            panic!("not settled");
        };
        assert_eq!((done.seq, done.repeated), (approved + 1, repeated));
    }
    assert_eq!(values(&store, &scope, "r").await, ["approved"]);
    let one = only(&store, &scope, "r").await;
    let settled = one.settled().unwrap();
    assert_eq!((settled.seq, settled.by.as_str()), (approved + 1, "r"));
    let kept = (settled.kept, settled.reason.as_str());
    assert_eq!(kept, (Some(approved), "the file says so"));
    // Nothing is overwritten.
    assert_eq!(history(&store, &scope, &spec(UNKNOWN)).await.len(), 2);

    // Who sees only one of the two is not told that anything was settled.
    let one = only(&store, &scope, "a").await;
    assert_eq!(one.settled(), None);

    let sent = seen(&scope, ("r", "again"), 10, None);
    let again = keep(&store, &scope, "r", &sent, spec("draft")).await;
    let one = only(&store, &scope, "r").await;
    assert!(one.is_conflict());
    let settled = one.settled().unwrap().seq;
    let after: Vec<_> = one
        .findings
        .iter()
        .map(|one| one.report > settled)
        .collect();
    assert_eq!(after, [false, true]);

    // The conflict that a resolver saw is not the one that is there now.
    let before = counts(&store).await;
    let settlements = count(&store, "coordination_settlement").await;
    let stale = decision(&scope, "t", approved, &[draft, approved], "draft");
    let answer = settle(&store, &scope, &sender("r"), &stale).await;
    assert_eq!(answer, Read::Refused(Denial::OtherFindings));
    assert_eq!(counts(&store).await, before);
    assert_eq!(count(&store, "coordination_settlement").await, settlements);
    assert_eq!(only(&store, &scope, "r").await, one);

    let what = decision(&scope, "u", again, &[approved, again], "approved");
    let done = settle(&store, &scope, &sender("r"), &what).await;
    assert!(matches!(done, Read::Found(_)), "{done:?}");
    assert_eq!(values(&store, &scope, "r").await, ["draft"]);
    node.shutdown().await;
}

/// Who may not settle, and what is no settlement. Nothing is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_a_resolver_settles_what_it_saw() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let (draft, approved) = conflict(&store, &scope, None).await;
    let both = [draft, approved];
    let of = |keep, saw: &[u64], loses| decision(&scope, "s", keep, saw, loses);
    let wrong = |field| Denial::Contradiction { field };
    let needs = "a resolver";
    let before = counts(&store).await;
    for (by, what, expected) in [
        ("nobody", of(draft, &both, "approved"), Denial::NoGrant),
        (
            "a",
            of(draft, &both, "approved"),
            Refusal::NotPermitted { needs }.into(),
        ),
        ("r", of(draft, &[draft], "approved"), wrong("saw")),
        ("r", of(9, &both, "approved"), wrong("keep")),
        // It supersedes what it keeps, or what it was not about.
        ("r", of(draft, &both, "draft"), wrong("supersedes")),
        ("r", of(draft, &both, "none"), wrong("supersedes")),
        ("r2", of(draft, &both, "approved"), wrong("actor")),
    ] {
        let answer = settle(&store, &scope, &sender(by), &what).await;
        assert_eq!(answer, Read::Refused(expected), "{by}");
    }
    assert_eq!(counts(&store).await, before);
    assert_eq!(count(&store, "coordination_settlement").await, 0);
    node.shutdown().await;
}

/// A resolver that keeps none leaves nothing to stand, until something is reported.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_resolver_may_keep_none() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let (draft, approved) = conflict(&store, &scope, None).await;
    let mut what = decision(&scope, "s", draft, &[draft, approved], "draft");
    what.keep = None;
    let done = settle(&store, &scope, &sender("r"), &what).await;
    assert!(matches!(done, Read::Found(_)), "{done:?}");
    assert_eq!(known(&store, &scope, &sender("r")).await, []);
    let all = history(&store, &scope, &spec(UNKNOWN)).await;
    assert_eq!(all.len(), 2);
    for one in &all {
        assert_eq!(one.settled.as_ref().map(|one| one.kept), Some(None));
        assert!(!one.stands);
    }
    // Its sender takes back a report that was settled, and that changes nothing else.
    let sent = corrects(seen(&scope, ("r", "2"), 40, None), "r", &["draft"]);
    keep(&store, &scope, "r", &sent, spec("retired")).await;
    assert_eq!(values(&store, &scope, "r").await, ["retired"]);
    node.shutdown().await;
}

/// C06: of two resolvers that decide on the same conflict, one is told that it is
/// another by now.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c06_two_resolvers_settle_once() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let (draft, approved) = conflict(&store, &scope, None).await;
    let both = [draft, approved];
    let one = decision(&scope, "s", approved, &both, "draft");
    let mut other = decision(&scope, "t", draft, &both, "approved");
    let sent = seen(&scope, ("r2", "t"), 50, None);
    other.sent = corrects(sent, "r2", &["approved"]);
    let (r, r2) = (sender("r"), sender("r2"));
    let (one, other) = tokio::join!(
        settle(&store, &scope, &r, &one),
        settle(&store, &scope, &r2, &other)
    );
    let answers = [one, other];
    let settled = answers.iter().filter(|one| matches!(one, Read::Found(_)));
    assert_eq!(settled.count(), 1);
    assert!(answers.contains(&Read::Refused(Denial::OtherFindings)));
    assert_eq!(count(&store, "coordination_settlement").await, 2);
    node.shutdown().await;
}

/// Where a request names a human decision, a person settles what came with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_person_settles_where_a_request_names_a_human_decision() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let mut asks = serde_json::to_value(content(&[], "a fix")).unwrap();
    let human = json!([{ "id": "fixed", "text": "both forms", "humanDecision": true }]);
    *asks.pointer_mut("/acceptance").unwrap() = human;
    let create = Sent::create(&scope, "p", serde_json::from_value(asks).unwrap());
    recorded(&store, &scope, "asker", &create).await;
    let (draft, approved) = conflict(&store, &scope, Some("p")).await;
    let what = decision(&scope, "s", approved, &[draft, approved], "draft");
    let before = counts(&store).await;
    for presence in [Presence::Program, Presence::SignedIn, Presence::Person] {
        let by = Sender {
            presence,
            ..sender("r")
        };
        let answer = settle(&store, &scope, &by, &what).await;
        if presence == Presence::Person {
            assert!(matches!(answer, Read::Found(_)), "{answer:?}");
        } else {
            assert_eq!(answer, Read::Refused(Refusal::NeedsPerson.into()));
            assert_eq!(counts(&store).await, before);
        }
    }
    node.shutdown().await;
}

/// C14, B-11: a settlement goes with any finding that it was about, with its reason
/// and the bytes that brought it, and what is left is decided as if it had not been.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c14_an_erasure_takes_the_settlement_of_what_it_erases() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let create = Sent::create(&scope, "p", content(&[], "a fix"));
    recorded(&store, &scope, "asker", &create).await;
    let (draft, approved) = conflict(&store, &scope, Some("p")).await;
    let sent = seen(&scope, ("r2", "other"), 5, None);
    let other = found(Aspect::SpecStatus, "retired", Some(HEAD));
    let retired = keep(&store, &scope, "r2", &sent, other).await;
    // It keeps one that is not of the request, and saw one that is.
    let what = decision(&scope, "s", draft, &[draft, approved, retired], "approved");
    let done = settle(&store, &scope, &sender("r"), &what).await;
    assert!(matches!(done, Read::Found(_)), "{done:?}");
    assert_eq!(values(&store, &scope, "r").await, ["draft"]);

    erase(&store, &scope).await;
    assert_eq!(count(&store, "coordination_settlement").await, 0);
    assert_eq!(values(&store, &scope, "r").await, ["draft", "retired"]);
    let left: Vec<String> = texts(&store).await;
    assert!(left.iter().all(|text| !text.contains("the file says so")));
    assert_eq!(left.len(), 2, "the reports of the two that are left");
    node.shutdown().await;
}

async fn texts(store: &StoreHandle) -> Vec<String> {
    #[derive(serde::Deserialize)]
    struct Text {
        text: String,
    }
    let sql = "SELECT CAST(bytes AS TEXT) AS text FROM coordination_object";
    let rows: Vec<Text> = store.query_consistent(sql, vec![]).await.unwrap();
    rows.into_iter().map(|row| row.text).collect()
}

/// The rows of a table in the node's own copy, once there are `expected`.
async fn own_copy(store: &StoreHandle, expected: i64) {
    #[derive(serde::Deserialize)]
    struct Count {
        count: i64,
    }
    let mut last = -1;
    for _ in 0..200 {
        let sql = "SELECT COUNT(*) AS count FROM coordination_settlement";
        if let Ok(rows) = store.query::<Count>(sql, vec![]).await {
            last = rows.first().unwrap().count;
        }
        if last == expected {
            return;
        }
        tokio::time::sleep(core::time::Duration::from_millis(50)).await;
    }
    panic!("the node has {last} rows, not {expected}");
}

/// B-11: the schema removes a whole settlement and the bytes that brought it with any
/// finding that it was about, with those bytes, and with the scope's head, whatever
/// statement deletes these.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_schema_removes_settlements_on_every_node() {
    let nodes = three_nodes().await;
    let handles: Vec<_> = nodes.iter().map(|(store, _)| store.handle()).collect();
    let store = handles.first().unwrap();
    store.migrate(aicortex_store::migrations()).await.unwrap();
    for (key, sql) in [
        (
            "one",
            "DELETE FROM coordination_finding WHERE scope_id = ?1 AND value = 'draft'",
        ),
        (
            "two",
            "DELETE FROM coordination_finding WHERE scope_id = ?1 AND value = 'approved'",
        ),
        (
            "three",
            "DELETE FROM coordination_object WHERE scope_id = ?1 AND object_id IN (
                 SELECT original FROM coordination_settlement WHERE scope_id = ?1)",
        ),
        ("four", "DELETE FROM coordination_head WHERE scope_id = ?1"),
    ] {
        let scope = scope(key);
        opened(store, &scope).await;
        let (draft, approved) = conflict(store, &scope, None).await;
        let what = decision(&scope, "s", approved, &[draft, approved], "draft");
        let done = settle(store, &scope, &sender("r"), &what).await;
        assert!(matches!(done, Read::Found(_)), "{done:?}");
        for handle in &handles {
            own_copy(handle, 2).await;
        }
        let with = vec![Value::from(&aicortex_store::ScopeId::of(&scope))];
        run(store, sql, with).await;
        for handle in &handles {
            own_copy(handle, 0).await;
        }
        let left = texts(store).await;
        let settling = String::from_utf8(what.sent.original.clone()).unwrap();
        assert!(
            !left.contains(&settling),
            "{key}: the bytes that brought it"
        );
    }
    for (store, _) in &nodes {
        store.shutdown().await.unwrap();
    }
}
