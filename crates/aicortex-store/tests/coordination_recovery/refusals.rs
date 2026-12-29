//! What the gate holds back is on record, and nobody can check a guess against it once
//! its scope is erased (spec 045 D-9, D-38; 013 B-9).

use aicortex_store::coordination_refusal::{KIND, material, staged};
use aicortex_store::{
    Authority, CoordinationReports, DecisionKeyId, DecisionKeyRepo, Denial, Eraser, Occurrence,
    Read,
};
use aicortex_types::Scope;
use rahi_store::StoreHandle;
use serde_json::Value as Json;

use super::{
    common::{self, Fixture},
    coordination_support::*,
};

const TOKEN: &str = concat!("AKIA", "4QD7XZLM2VNBKTRW");

/// The Decisions about what was held back.
async fn decisions(store: &StoreHandle) -> Vec<Json> {
    #[derive(serde::Deserialize)]
    struct Staged {
        said: String,
    }
    let sql = "SELECT CAST(decision AS TEXT) AS said FROM decision_outbox ORDER BY decision_id";
    let staged: Vec<Staged> = store.query_consistent(sql, vec![]).await.unwrap();
    let read = staged.iter().map(|one| serde_json::from_str(&one.said));
    let all: Vec<Json> = read.collect::<Result<_, _>>().unwrap();
    all.into_iter()
        .filter(|one| one.pointer("/kind").and_then(Json::as_str) == Some(KIND))
        .collect()
}

fn text<'a>(decision: &'a Json, at: &str) -> &'a str {
    decision.pointer(at).and_then(Json::as_str).unwrap()
}

/// The digest that anybody could make.
fn unkeyed(bytes: &[u8]) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, bytes);
    let hex = digest.as_ref().iter().map(|byte| format!("{byte:02x}"));
    hex.collect()
}

/// Whether the digest of `decision` is that of `original`.
async fn confirms(store: &StoreHandle, scope: &Scope, decision: &Json, original: &[u8]) -> bool {
    let key = DecisionKeyId::parse(text(decision, "/payload/digest/key_id"));
    let digest = text(decision, "/payload/digest/digest");
    DecisionKeyRepo::verify(store, scope, &key, &material(original).unwrap(), digest)
        .await
        .unwrap()
}

/// C25, C08: a request and a report that hold a credential are refused and recorded,
/// each under a key of its own, without a word of them. Erasing the scope takes the
/// keys.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c25_what_was_held_back_cannot_be_confirmed_after_an_erasure() {
    let node = common::node().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let wanted = format!("publish {TOKEN}");
    let sent = Sent::create(&scope, "vellichor", content(&[], &wanted));
    let by = sender("asker");
    for _ in 0..2 {
        let denial = refused(&store, &scope, &by, &sent).await;
        assert!(matches!(denial, Denial::Withheld { .. }), "{denial:?}");
    }
    let before = counts(&store).await;
    let report = Occurrence {
        event: &sent.event,
        findings: &[],
        original: &sent.original,
    };
    let told = CoordinationReports::record(&store, &scope, &by, report, NOW).await;
    assert!(matches!(
        told.unwrap(),
        Read::Refused(Denial::Withheld { .. })
    ));
    assert_eq!(counts(&store).await, before);

    let recorded = decisions(&store).await;
    assert_eq!(recorded.len(), 3);
    let mut digests = std::collections::BTreeSet::new();
    for decision in &recorded {
        let said = decision.to_string();
        for word in [TOKEN, "vellichor", "publish", "slash", "urn:test:cli"] {
            assert!(!said.contains(word), "{word} in {said}");
        }
        for bytes in [&sent.original, &material(&sent.original).unwrap()] {
            assert!(!said.contains(&unkeyed(bytes)));
        }
        assert_eq!(text(decision, "/payload/reason_code"), "secret_detected");
        assert_eq!(text(decision, "/payload/scope"), scope.to_string());
        assert_eq!(text(decision, "/payload/digest/algorithm"), "HMAC-SHA-256");
        assert!(confirms(&store, &scope, decision, &sent.original).await);
        let other = Sent::create(&scope, "vellichor", content(&[], "publish nothing"));
        assert!(!confirms(&store, &scope, decision, &other.original).await);
        digests.insert(text(decision, "/payload/digest/digest").to_owned());
    }
    assert_eq!(digests.len(), 3);

    let authority = Authority::of(scope.owner.clone());
    Eraser::new()
        .erase_scope(&store, &node.ledger, &scope, &authority, 100, NOW)
        .await
        .unwrap();
    for decision in &recorded {
        assert!(!confirms(&store, &scope, decision, &sent.original).await);
    }
    node.shutdown().await;
}

/// A refusal that is recorded after its scope was erased leaves no key behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refusal_recorded_after_an_erasure_has_no_key() {
    let node = common::node().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let sent = Sent::create(&scope, "q", content(&[], TOKEN));
    let record = || staged(&scope, &sender("asker"), &sent.original, "aws", NOW).unwrap();
    store.txn(record().into_statements()).await.unwrap();
    assert_eq!(count(&store, "decision_key").await, 1);
    let late = record();
    let authority = Authority::of(scope.owner.clone());
    Eraser::new()
        .erase_scope(&store, &node.ledger, &scope, &authority, 100, NOW)
        .await
        .unwrap();
    store.txn(late.into_statements()).await.unwrap();
    assert_eq!(count(&store, "decision_key").await, 0);
    node.shutdown().await;
}

/// Any other refusal leaves no Decision, and neither does somebody without a grant.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_what_the_gate_holds_back_is_recorded() {
    let node = Fixture::migrated().await;
    let (store, scope) = (node.handle(), scope("almanac"));
    opened(&store, &scope).await;
    let plain = Sent::create(&scope, "p", content(&[], "a fix"));
    recorded(&store, &scope, "asker", &plain).await;
    let mut other = plain.clone();
    other.original.push(b' ');
    let denial = refused(&store, &scope, &sender("asker"), &other).await;
    assert_eq!(denial, Denial::IdentityConflict);
    let secret = Sent::create(&scope, "q", content(&[], TOKEN));
    let denial = refused(&store, &scope, &sender("x"), &secret).await;
    assert_eq!(denial, Denial::NoGrant);
    assert!(decisions(&store).await.is_empty());
    assert_eq!(count(&store, "decision_key").await, 0);
    node.shutdown().await;
}
