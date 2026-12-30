//! Which conflicts and which changed evidence wait for whom (spec 045 B-8, D-41).

use aicortex_store::{Attention, Denial, Known, Read, ScopeId, attention};
use aicortex_types::Scope;
use aicortex_types::coordination_finding::{Aspect, UNKNOWN};
use rahi_store::{StoreHandle, Value};

use super::{
    common::Fixture,
    coordination_support::*,
    findings::{HEAD, found, keep, known, pull, seen},
};

async fn waits(store: &StoreHandle, scope: &Scope, by: &str) -> Attention {
    match attention(store, scope, &sender(by)).await {
        Ok(Read::Found(attention)) => attention,
        other => panic!("not read: {other:?}"),
    }
}

fn values(known: &Known) -> Vec<&str> {
    let all = known.findings.iter();
    all.map(|one| one.finding.parts().value.as_str()).collect()
}

/// What each change says: the request, what came with it and what stands.
fn changes(all: &Attention) -> Vec<(&str, &str, Vec<&str>)> {
    let all = all.changed.iter();
    all.map(|one| {
        let was = one.was.finding.parts().value.as_str();
        (one.request.as_str(), was, values(&one.now))
    })
    .collect()
}

/// A request `p` for the repository of `a` and `b`.
async fn asked(store: &StoreHandle, scope: &Scope) {
    opened(store, scope).await;
    let create = Sent::create(scope, "p", content(&[], "a fix"));
    recorded(store, scope, "asker", &create).await;
}

async fn close(store: &StoreHandle, scope: &Scope) {
    let sql = "UPDATE coordination_request SET work = 'cancelled' WHERE scope_id = ?1";
    run(store, sql, vec![Value::from(&ScopeId::of(scope))]).await;
}

/// A conflict waits for who has its request and for a resolver, and for nobody else
/// who may see it. Once the request is closed it waits for the resolver alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_conflict_waits_for_who_has_its_request_and_for_a_resolver() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    asked(&store, &scope).await;
    let spec = |value| found(Aspect::SpecStatus, value, Some(HEAD));
    for (id, value) in [("1", "draft"), ("2", "approved")] {
        let sent = seen(&scope, ("r", id), 10, Some("p"));
        keep(&store, &scope, "r", &sent, spec(value)).await;
    }
    for by in ["a", "r"] {
        let all = waits(&store, &scope, by).await;
        let conflicts: Vec<_> = all.conflicts.iter().map(values).collect();
        assert_eq!(conflicts, [["draft", "approved"]], "{by}");
        assert_eq!((all.all_conflicts, all.all_changed), (1, 0), "{by}");
    }
    // The owner of requests sees all of it, and it is not theirs to do.
    assert_eq!(waits(&store, &scope, "asker").await, Attention::default());
    assert_eq!(
        known(&store, &scope, &sender("asker")).await.len(),
        1,
        "it is there to be read"
    );
    close(&store, &scope).await;
    assert_eq!(waits(&store, &scope, "a").await.all_conflicts, 0);
    assert_eq!(waits(&store, &scope, "r").await.all_conflicts, 1);
    let stranger = attention(&store, &scope, &sender("nobody")).await;
    assert!(matches!(stranger, Ok(Read::Refused(Denial::NoGrant))));
    node.shutdown().await;
}

/// Evidence of a request has changed when what stands says something else, and not
/// when the same was seen again or when the request itself brought the news.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn evidence_of_a_request_changes_with_another_value() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    asked(&store, &scope).await;
    for (id, by, at, about, value, expected) in [
        ("1", "a", 10, Some("p"), "open", None),
        // The same, only newer.
        ("2", "b", 20, Some("p"), "open", None),
        // The request's own news.
        ("3", "a", 30, Some("p"), "closed", None),
        ("4", "a", 40, Some("p"), "open", None),
        // News from elsewhere, which the recipients see because a request brings it.
        ("5", "a", 50, None, "merged", Some(("open", "merged"))),
        ("6", "a", 60, None, UNKNOWN, Some(("open", UNKNOWN))),
        // The request says what stands again.
        ("7", "a", 70, Some("p"), UNKNOWN, None),
    ] {
        let sent = seen(&scope, (by, id), at, about);
        keep(&store, &scope, by, &sent, pull(value)).await;
        let all = waits(&store, &scope, "a").await;
        let expected: Vec<_> = expected
            .into_iter()
            .map(|(was, now)| ("p", was, vec![now]))
            .collect();
        assert_eq!(changes(&all), expected, "after {id}");
        assert_eq!(all.all_changed, u64::from(!expected.is_empty()));
    }
    node.shutdown().await;
}

/// What a caller may not see changes nothing for it, and a closed request waits for
/// nobody.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_that_a_caller_does_not_see_is_not_hinted_at() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    asked(&store, &scope).await;
    let sent = seen(&scope, ("a", "1"), 10, Some("p"));
    keep(&store, &scope, "a", &sent, pull("open")).await;
    let sent = seen(&scope, ("r", "2"), 20, None);
    keep(&store, &scope, "r", &sent, pull("merged")).await;
    assert_eq!(waits(&store, &scope, "a").await, Attention::default());
    // A resolver has the request only once its work is reported.
    assert_eq!(waits(&store, &scope, "r").await, Attention::default());
    let sql = "UPDATE coordination_request SET work = 'reported' WHERE scope_id = ?1";
    run(&store, sql, vec![Value::from(&ScopeId::of(&scope))]).await;
    let all = waits(&store, &scope, "r").await;
    assert_eq!(changes(&all), [("p", "open", vec!["merged"])]);
    // It says who had said the one before, to who sees that one.
    let one = all.changed.first().unwrap().now.findings.first().unwrap();
    assert!(one.follows_another);
    close(&store, &scope).await;
    assert_eq!(waits(&store, &scope, "r").await, Attention::default());
    node.shutdown().await;
}

/// More than an answer names are counted, and the latest come first.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_an_answer_leaves_out_is_counted() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    asked(&store, &scope).await;
    let mut last = 0;
    for id in 0..21 {
        for value in ["draft", "approved"] {
            let commit = format!("{id:040x}");
            let finding = found(Aspect::SpecStatus, value, Some(&commit));
            let sent = seen(&scope, ("a", &format!("{id}-{value}")), 10, Some("p"));
            last = keep(&store, &scope, "a", &sent, finding).await;
        }
    }
    let all = waits(&store, &scope, "a").await;
    assert_eq!((all.conflicts.len(), all.all_conflicts), (20, 21));
    let first = all.conflicts.first().unwrap().findings.last().unwrap();
    assert_eq!(first.report, last);
    node.shutdown().await;
}
