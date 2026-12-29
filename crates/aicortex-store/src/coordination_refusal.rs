//! The record of a submission or a report that the gate held back (spec 013 B-9,
//! spec 045 D-9, D-38).
//!
//! Nothing of it is stored. The Decision says who sent something to which scope, which
//! detector held it back, and a digest under a key of its own. The key is a row of the
//! scope and goes with it, and then nobody can check a guess against the digest.

use aicortex_gate::normalize;
use aicortex_types::Scope;
use rahi_ledger::{Decision, DecisionId, DecisionKind, Outcome};
use rahi_store::{StoreHandle, TxnBuilder};
use rahi_types::{Error, UnixSeconds};
use serde_json::{Value, json};

use crate::coordination_repo::Sender;
use crate::decision_key::DIGEST_ALGORITHM;
use crate::{DecisionKey, DecisionKeyRepo, DecisionOutbox, ReasonCode};

/// The kind of the Decision.
pub const KIND: &str = "coordination.gate.refuse";

/// What the digest is taken over: the body with every text in it normalized, as the
/// gate read it. `None` when it is no JSON, which the gate never held back.
#[must_use]
pub fn material(original: &[u8]) -> Option<Vec<u8>> {
    let read = serde_json::from_slice(original).ok()?;
    serde_json::to_vec(&normalized(read)).ok()
}

fn normalized(value: Value) -> Value {
    match value {
        Value::String(text) => Value::String(normalize::text(&text)),
        Value::Array(all) => Value::Array(all.into_iter().map(normalized).collect()),
        Value::Object(all) => Value::Object(
            all.into_iter()
                .map(|(name, one)| (normalize::text(&name), normalized(one)))
                .collect(),
        ),
        other => other,
    }
}

/// Record that `detector` held back what `by` sent.
pub(crate) async fn record(
    store: &StoreHandle,
    scope: &Scope,
    by: &Sender,
    original: &[u8],
    detector: &str,
    now: UnixSeconds,
) -> Result<(), Error> {
    let material = material(original)
        .ok_or_else(|| Error::Integrity("the gate read what is no JSON".to_owned()))?;
    let key = DecisionKey::mint()?;
    let mut txn = TxnBuilder::new();
    DecisionKeyRepo::stage(&mut txn, scope, &key, None, now);
    let decision = Decision::new(
        DecisionId::new(format!("{KIND}-{}", uuid::Uuid::now_v7().simple())),
        DecisionKind::new(KIND),
        by.subject.clone(),
        Outcome::Deny,
        "the write gate held back what was sent to a coordination scope",
    )
    .with_payload(json!({
        "scope": scope.to_string(),
        "reason_code": ReasonCode::SecretDetected.label(),
        "detector": detector,
        "digest": {
            "digest": key.digest(&material),
            "algorithm": DIGEST_ALGORITHM,
            "key_id": key.id().as_str(),
        },
    }));
    txn.push(DecisionOutbox::stage(scope, &decision, now)?);
    store.txn(txn.into_statements()).await?;
    Ok(())
}
