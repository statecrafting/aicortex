//! The predicate registry against rahi's single-voter harness (spec 050
//! AC-3, B-15, FR-005).
//!
//! Registering a version stages one row in the caller's transaction and
//! stages its Decision beside it; the ledger then holds one Decision
//! naming the namespace, the version, the document digest and the
//! registering subject. Registering the same version again with identical
//! content stages nothing; with different content, or with a changed value
//! type or cardinality, it is refused before anything is staged.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use aicortex_claims::RegistrySnapshot;
use aicortex_store::{
    DecisionOutbox, KIND_REGISTER, OperatorPredicateConfig, PredicateRegistrationGrant,
    PredicateRegistryRepo, Registration, document_digest,
};
use aicortex_types::PredicateSet;
use rahi_ledger::{Hash, Ledger, LedgerSigner};
use rahi_store::TxnBuilder;
use rahi_types::{Error, UnixSeconds};

const REGISTRIES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../aicortex-claims/testdata/registries"
);

fn document(name: &str) -> serde_json::Value {
    let text = std::fs::read_to_string(format!("{REGISTRIES}/{name}")).expect("the fixture reads");
    serde_json::from_str(&text).expect("the fixture parses")
}

fn set(document: serde_json::Value) -> PredicateSet {
    serde_json::from_value(document).expect("a legal predicate set")
}

async fn register(
    store: &rahi_store::StoreHandle,
    set: &PredicateSet,
) -> Result<Registration, Error> {
    let snapshot = PredicateRegistryRepo::snapshot(store).await?;
    let mut txn = TxnBuilder::new();
    let config = OperatorPredicateConfig::new(
        common::sub("registrar"),
        vec![PredicateRegistrationGrant::new(
            set.namespace().clone(),
            set.version(),
            document_digest(set)?,
        )],
    )?;
    let plan = PredicateRegistryRepo::validate_registration(&snapshot, set, &config)
        .map_err(|error| Error::Validation(error.to_string()))?;
    let registration =
        PredicateRegistryRepo::stage_registration(&mut txn, plan, UnixSeconds::new(1_789_041_600))?;
    let statements = txn.into_statements();
    if !statements.is_empty() {
        store.txn(statements).await?;
    }
    Ok(registration)
}

#[tokio::test(flavor = "multi_thread")]
async fn ac003_registration_is_recorded_once_and_immutable() {
    let fixture = common::Fixture::migrated().await;
    let store = fixture.handle();
    let ledger = Ledger::open(
        store.clone(),
        LedgerSigner::from_seed([5u8; 32]),
        Hash::parse(format!("sha256:{}", "cd".repeat(32))).expect("a legal manifest hash"),
    )
    .await
    .expect("a fresh chain opens");

    let before = ledger.records().await.expect("the chain reads").len();
    let v1 = set(document("travel-v1.json"));
    let Registration::Registered { entry, decision } =
        register(&store, &v1).await.expect("version 1 registers")
    else {
        panic!("version 1 was not new");
    };
    assert_eq!(entry.kind, KIND_REGISTER);
    assert!(!entry.denied);
    assert_eq!(entry.payload["namespace"], "travel");
    assert_eq!(entry.payload["version"], 1);
    assert_eq!(
        entry.payload["digest"],
        document_digest(&v1).expect("a digest")
    );
    assert_eq!(
        entry.payload["registered_by"],
        common::sub("registrar").as_str()
    );
    // A host that appends the Decision itself, before or after the outbox
    // delivers it, still leaves one record.
    ledger
        .append(decision.as_ref().clone())
        .await
        .expect("the Decision appends");
    let report = DecisionOutbox::drain(&store, &ledger, UnixSeconds::new(1_789_041_700), 100)
        .await
        .expect("the outbox drains");
    assert_eq!((report.retried, report.dead), (0, 0));
    ledger
        .append(*decision)
        .await
        .expect("a second append is a no-op");
    let records = ledger.records().await.expect("the chain reads");
    assert_eq!(records.len(), before + 1, "one registration, one Decision");
    assert!(ledger.verify().await.is_ok());

    let snapshot = PredicateRegistryRepo::snapshot(&store)
        .await
        .expect("the registry reads");
    assert_eq!(
        snapshot.set(v1.namespace(), 1),
        Some(&v1),
        "the stored document reads back"
    );

    // FR-005: identical content under a registered version is a no-op.
    assert_eq!(
        register(&store, &v1).await.expect("a no-op"),
        Registration::Unchanged
    );

    // FR-005: different content under a registered version is refused.
    let mut different = document("travel-v1.json");
    different["predicates"][6]["epistemic"] = serde_json::json!(["asserted", "confirmed"]);
    match register(&store, &set(different)).await {
        Err(Error::Validation(message)) if message.contains("different content") => {}
        other => panic!("different content under version 1: {other:?}"),
    }

    // FR-005: a later version may not change a value type or a cardinality.
    let mut retyped = document("travel-v1.json");
    retyped["version"] = serde_json::json!(2);
    retyped["predicates"][0]["value"] = serde_json::json!({ "type": "text" });
    match register(&store, &set(retyped)).await {
        Err(Error::Validation(message)) => {
            assert!(message.contains("value_type_changed"), "{message}")
        }
        other => panic!("a changed value type: {other:?}"),
    }
    let mut recounted = document("travel-v1.json");
    recounted["version"] = serde_json::json!(2);
    recounted["predicates"][1]["cardinality"] = serde_json::json!("one");
    recounted["predicates"][1]
        .as_object_mut()
        .expect("an object")
        .remove("slot");
    match register(&store, &set(recounted)).await {
        Err(Error::Validation(message)) => {
            assert!(message.contains("cardinality_changed"), "{message}")
        }
        other => panic!("a changed cardinality: {other:?}"),
    }

    // An additive version 2 registers beside version 1.
    let v2 = set(document("travel-v2.json"));
    assert!(matches!(
        register(&store, &v2).await,
        Ok(Registration::Registered { .. })
    ));
    let snapshot = PredicateRegistryRepo::snapshot(&store)
        .await
        .expect("the registry reads");
    assert_eq!(snapshot.sets().count(), 2);

    // The table's key refuses a second row for a version whatever the rule
    // said: a transaction that stages one fails.
    let mut txn = TxnBuilder::new();
    let empty = RegistrySnapshot::new();
    let config = OperatorPredicateConfig::new(
        common::sub("racer"),
        vec![PredicateRegistrationGrant::new(
            v1.namespace().clone(),
            v1.version(),
            document_digest(&v1).expect("a digest"),
        )],
    )
    .expect("non-empty operator config");
    let plan = PredicateRegistryRepo::validate_registration(&empty, &v1, &config)
        .expect("an empty snapshot admits it");
    PredicateRegistryRepo::stage_registration(&mut txn, plan, UnixSeconds::new(1_789_041_700))
        .expect("the authorized plan stages");
    assert!(
        store.txn(txn.into_statements()).await.is_err(),
        "the primary key holds"
    );

    fixture.shutdown().await;
}

/// 053 B-12: a process that commits a registration and dies before it can
/// append anything still gets the Decision into the chain, because the
/// Decision committed with the row.
#[tokio::test(flavor = "multi_thread")]
async fn b12_a_committed_registration_reaches_the_chain_without_the_caller() {
    let fixture = common::Fixture::migrated().await;
    let store = fixture.handle();
    let ledger = Ledger::open(
        store.clone(),
        LedgerSigner::from_seed([5u8; 32]),
        Hash::parse(format!("sha256:{}", "cd".repeat(32))).expect("a legal manifest hash"),
    )
    .await
    .expect("a fresh chain opens");

    let v1 = set(document("travel-v1.json"));
    // The returned entry is lost with the process.
    drop(register(&store, &v1).await.expect("version 1 registers"));
    // After the restart the same registration is a no-op.
    assert_eq!(
        register(&store, &v1).await.expect("a no-op"),
        Registration::Unchanged
    );

    for at in [1_789_041_700, 1_789_041_800] {
        DecisionOutbox::drain(&store, &ledger, UnixSeconds::new(at), 100)
            .await
            .expect("the outbox drains");
    }
    let registered: Vec<_> = ledger
        .records()
        .await
        .expect("the chain reads")
        .iter()
        .map(|record| record.decision().expect("a record decodes"))
        .filter(|decision| decision.kind.as_str() == KIND_REGISTER)
        .collect();
    assert_eq!(registered.len(), 1, "one registration, one Decision");
    let payload = registered[0].payload.as_value();
    assert_eq!(payload["namespace"], "travel");
    assert_eq!(payload["version"], 1);
    assert_eq!(payload["digest"], document_digest(&v1).expect("a digest"));
    assert!(ledger.verify().await.is_ok());

    fixture.shutdown().await;
}

/// `travel-v1` at `version` with one more predicate, `p`, of `value_type`.
fn with_predicate_p(version: u32, value_type: &str) -> PredicateSet {
    let mut next = document("travel-v1.json");
    next["version"] = serde_json::json!(version);
    let mut p = next["predicates"][1].clone();
    p["name"] = serde_json::json!("segment.p");
    p["value"] = serde_json::json!({ "type": value_type });
    next["predicates"].as_array_mut().expect("an array").push(p);
    set(next)
}

fn stage(txn: &mut TxnBuilder, snapshot: &RegistrySnapshot, set: &PredicateSet) {
    let config = OperatorPredicateConfig::new(
        common::sub("registrar"),
        vec![PredicateRegistrationGrant::new(
            set.namespace().clone(),
            set.version(),
            document_digest(set).expect("a digest"),
        )],
    )
    .expect("non-empty operator config");
    let plan = PredicateRegistryRepo::validate_registration(snapshot, set, &config)
        .expect("the plan validates against the snapshot it was given");
    PredicateRegistryRepo::stage_registration(txn, plan, UnixSeconds::new(1_789_041_700))
        .expect("the authorized plan stages");
}

/// FR-005 at commit: two plans validated against one snapshot cannot both
/// land, so a later version never retypes what an earlier one added.
#[tokio::test(flavor = "multi_thread")]
async fn fr005_a_plan_validated_against_a_stale_registry_does_not_commit() {
    let fixture = common::Fixture::migrated().await;
    let store = fixture.handle();
    register(&store, &set(document("travel-v1.json")))
        .await
        .expect("version 1 registers");
    let observed = PredicateRegistryRepo::snapshot(&store)
        .await
        .expect("the registry reads");
    let v2 = with_predicate_p(2, "text");
    let v3 = with_predicate_p(3, "integer");

    // Both in one builder: nothing lands.
    let mut both = TxnBuilder::new();
    stage(&mut both, &observed, &v2);
    stage(&mut both, &observed, &v3);
    assert!(
        store.txn(both.into_statements()).await.is_err(),
        "v2 and v3 both committed in one transaction"
    );

    // In two transactions: the first lands and the second does not.
    let mut first = TxnBuilder::new();
    stage(&mut first, &observed, &v2);
    let mut second = TxnBuilder::new();
    stage(&mut second, &observed, &v3);
    store
        .txn(first.into_statements())
        .await
        .expect("version 2 commits");
    assert!(
        store.txn(second.into_statements()).await.is_err(),
        "a plan that never saw version 2 committed after it"
    );
    let snapshot = PredicateRegistryRepo::snapshot(&store)
        .await
        .expect("the registry still reads");
    assert_eq!(snapshot.sets().count(), 2);

    fixture.shutdown().await;
}
