#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use std::collections::BTreeMap;

use aicortex_claims::{ClaimHistory, RegistrySnapshot, TxBound, ValidTime};
use aicortex_gate::{
    AdmissionPolicy, AdmittedClaim, AdmittedRetraction, ClaimContext, ClaimVerdict, Gate,
    RetractionRequest, RetractionVerdict, SourceState, TargetFacts,
};
use aicortex_store::{
    Authority, ClaimAppend, ClaimProposalRepo, ClaimRepo, Eraser, Erasure, Lifecycle, ScopeId,
    StoredClaim,
};
use aicortex_types::{
    Actor, ActorId, AuthorityLevel, Claim, ClaimId, ClaimParts, ClaimProposal, ClaimValue,
    ContentDigest, EpistemicStatus, Evidence, ExtractorVersion, Hex, MemoryId, Namespace,
    PartLocator, PredicateRef, PredicateSet, ProposalId, Provenance, Scope, SourceRef, SourceSpan,
    SourceSystem, Sourcing, SpanRange, SpanUnit, Stance, SubjectKey, SubjectKind, SubjectRef,
    SupersessionRule, ValidTimeMode,
};
use rahi_store::{Envelope, Statement, TxnBuilder, Value};
use rahi_types::{Revision, Sub, UnixSeconds};

fn at(value: u64) -> UnixSeconds {
    UnixSeconds::new(1_800_100_000 + value)
}

fn registry() -> RegistrySnapshot {
    let set: PredicateSet = serde_json::from_str(include_str!(
        "../../aicortex-claims/testdata/registries/travel-v1.json"
    ))
    .unwrap();
    RegistrySnapshot::from_sets([set]).unwrap()
}

fn proposal(id: u128, source: MemoryId, key: &str) -> ClaimProposal {
    let predicate = PredicateRef::parse("travel:booking.locator@1").unwrap();
    let mut provenance = Provenance::captured(
        SourceRef::new(SourceSystem::new("mail").unwrap()),
        at(0),
        at(1),
    );
    provenance.derived_from.push(source);
    ClaimProposal {
        id: ProposalId::from_uuid(uuid::Uuid::from_u128(10_000 + id)),
        claim: Claim::new(ClaimParts {
            id: ClaimId::from_uuid(uuid::Uuid::from_u128(id)),
            scope: common::scope("traveler"),
            subject: SubjectRef {
                namespace: Namespace::new("travel").unwrap(),
                kind: SubjectKind::new("booking").unwrap(),
                key: SubjectKey::new(key).unwrap(),
            },
            predicate,
            value: ClaimValue::Text("PNR-SENSITIVE".to_owned()),
            slot: None,
            epistemic: EpistemicStatus::plain(Stance::Asserted).unwrap(),
            provenance,
        }),
        proposer: Actor::human(ActorId::new("sub-traveler").unwrap()),
        evidence: vec![Evidence::UserStatement {
            by: Sub::new("sub-traveler"),
            authority: AuthorityLevel::UserAsserted,
        }],
        relations: Vec::new(),
        proposed_at: at(2),
    }
}

fn admit(proposal: &ClaimProposal, source: MemoryId) -> AdmittedClaim {
    let context = ClaimContext {
        sources: BTreeMap::from([(source, SourceState::Available)]),
        targets: BTreeMap::new(),
    };
    match Gate::standard().evaluate_claim(
        proposal,
        &registry(),
        &AdmissionPolicy::initial(),
        &context,
    ) {
        ClaimVerdict::Admit(value) => *value,
        other => panic!("claim was not admitted: {other:?}"),
    }
}

/// Admit a retraction by the scope's owner, of a claim said to rest on
/// `sourcing`, with every memory it cites said to be available. The store
/// checks both again in the transaction.
fn admit_retraction(
    scope: &Scope,
    target: ClaimId,
    reason: &str,
    provenance: Provenance,
    sourcing: Sourcing,
) -> AdmittedRetraction {
    let cited = provenance
        .derived_from
        .iter()
        .chain(provenance.spans.iter().map(|span| &span.source));
    let context = ClaimContext {
        sources: cited.map(|id| (*id, SourceState::Available)).collect(),
        targets: BTreeMap::from([(
            target,
            TargetFacts {
                scope: scope.clone(),
                authority: AuthorityLevel::UserAsserted,
                sourcing,
                import_approvals: Vec::new(),
            },
        )]),
    };
    let request = RetractionRequest {
        scope: scope.clone(),
        target,
        reason: reason.to_owned(),
        by: Actor::human(ActorId::new(scope.owner.as_str()).unwrap()),
        provenance,
    };
    match Gate::standard().evaluate_retraction(&request, &context) {
        RetractionVerdict::Admit(admitted) => *admitted,
        RetractionVerdict::Refuse(reason) => panic!("retraction refused: {reason:?}"),
    }
}

fn work(claim: &Claim) -> Envelope {
    Envelope::new(
        "claim",
        Some("sub-traveler".to_owned()),
        claim.id.to_string(),
        Revision::new(1),
    )
}

async fn capture(node: &common::Node, scope: &Scope, text: &str) -> MemoryId {
    capture_from(node, scope, text, Vec::new()).await
}

async fn capture_from(
    node: &common::Node,
    scope: &Scope,
    text: &str,
    parents: Vec<MemoryId>,
) -> MemoryId {
    let mut memory = common::memory(scope, text, at(0).get());
    if !parents.is_empty() {
        memory.provenance = memory
            .provenance
            .derived(parents, ExtractorVersion::new("summarizer", "1").unwrap());
    }
    let admitted = common::admit(&memory);
    let mut txn = TxnBuilder::new();
    let captured = Lifecycle::new()
        .capture(&node.handle(), &mut txn, &admitted, &common::work(&memory))
        .await
        .unwrap();
    node.handle().txn(txn.into_statements()).await.unwrap();
    captured.id()
}

async fn append(node: &common::Node, proposal: &ClaimProposal, admitted: &AdmittedClaim) {
    let item = ClaimAppend {
        admitted,
        valid: ValidTime::Timeless,
        source_time: None,
        source_seq: None,
        valid_time_mode: ValidTimeMode::Timeless,
        supersession: SupersessionRule::ExplicitOnly,
        hostile_content: true,
    };
    let mut txn = TxnBuilder::new();
    ClaimRepo::stage_append(
        &mut txn,
        &ClaimHistory::new(),
        &[item],
        &Sub::new("writer"),
        at(3),
        &work(&proposal.claim),
    )
    .unwrap();
    node.handle().txn(txn.into_statements()).await.unwrap();
}

fn authority() -> Authority {
    Authority::of(Sub::new("sub-traveler")).because("user_request")
}

#[derive(serde::Deserialize)]
struct ErasedRow {
    subject_key: String,
    slot_key: Option<String>,
    claim: Option<String>,
    hostile_content: i64,
    erased: i64,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn source_erasure_without_cascade_marks_and_still_projects() {
    let node = common::node().await;
    let scope = common::scope("traveler");
    let source = capture(&node, &scope, "booking email").await;
    let proposal = proposal(101, source, "booking-one");
    let admitted = admit(&proposal, source);
    append(&node, &proposal, &admitted).await;
    Eraser::new()
        .erase(
            &node.handle(),
            &node.ledger,
            &Erasure::new(&scope, source, &authority(), at(10)),
        )
        .await
        .unwrap();
    let stored = ClaimRepo::get(
        &node.handle(),
        &scope,
        &proposal.claim.subject,
        proposal.claim.id,
    )
    .await
    .unwrap()
    .unwrap();
    let StoredClaim::Live(record) = stored else {
        panic!("non-cascade erased the claim")
    };
    assert!(record.origin_erased);
    let page = ClaimRepo::history(
        &node.handle(),
        &scope,
        &proposal.claim.subject,
        None,
        &TxBound::Sequence(i64::MAX as u64),
        0,
        10,
    )
    .await
    .unwrap();
    assert_eq!(page.history.claims().len(), 1);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn source_erasure_with_cascade_blanks_attributable_content_and_leaves_tombstone() {
    let node = common::node().await;
    let scope = common::scope("traveler");
    let source = capture(&node, &scope, "booking email").await;
    let proposal = proposal(102, source, "booking-two");
    let admitted = admit(&proposal, source);
    append(&node, &proposal, &admitted).await;
    Eraser::new()
        .erase(
            &node.handle(),
            &node.ledger,
            &Erasure::new(&scope, source, &authority(), at(10)).cascading(),
        )
        .await
        .unwrap();
    assert!(
        ClaimRepo::get(
            &node.handle(),
            &scope,
            &proposal.claim.subject,
            proposal.claim.id
        )
        .await
        .unwrap()
        .is_none()
    );
    assert!(matches!(
        ClaimRepo::resolve_tombstone(
            &node.handle(),
            &scope,
            &proposal.claim.subject,
            proposal.claim.id
        )
        .await
        .unwrap(),
        Some(StoredClaim::Tombstone { .. })
    ));
    let rows: Vec<ErasedRow> = node.handle().query_consistent(
        "SELECT subject_key, slot_key, claim, hostile_content, erased FROM claim_history WHERE scope_id = ?1 AND claim_id = ?2",
        vec![Value::from(&ScopeId::of(&scope)), Value::from(proposal.claim.id.to_string())],
    ).await.unwrap();
    assert_eq!(rows[0].subject_key, "");
    assert_eq!(rows[0].slot_key, None);
    assert_eq!(rows[0].claim, None);
    assert_eq!(rows[0].hostile_content, 0);
    assert_eq!(rows[0].erased, 1);
    let page = ClaimRepo::history(
        &node.handle(),
        &scope,
        &proposal.claim.subject,
        None,
        &TxBound::Sequence(i64::MAX as u64),
        0,
        10,
    )
    .await
    .unwrap();
    assert!(page.history.claims().is_empty());
    node.shutdown().await;
}

/// 052 B-12 and 014 B-8: what a cascade erases, it erases as thoroughly as the
/// memory it started from.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cascade_reaches_claims_and_derivatives_of_the_memories_it_erases() {
    let node = common::node().await;
    let scope = common::scope("traveler");
    let root = capture(&node, &scope, "booking email").await;
    let derived = capture_from(&node, &scope, "a summary of the email", vec![root]).await;
    let further = capture_from(&node, &scope, "a note on the summary", vec![derived]).await;
    let unrelated = capture(&node, &scope, "another email").await;
    let cites_derived = proposal(104, derived, "booking-four");
    append(&node, &cites_derived, &admit(&cites_derived, derived)).await;
    let kept = proposal(105, unrelated, "booking-five");
    append(&node, &kept, &admit(&kept, unrelated)).await;

    let erased = Eraser::new()
        .erase(
            &node.handle(),
            &node.ledger,
            &Erasure::new(&scope, root, &authority(), at(10)).cascading(),
        )
        .await
        .unwrap();
    assert_eq!(erased.cascaded, vec![derived]);

    #[derive(serde::Deserialize)]
    struct Row {
        claim_id: String,
        claim: Option<String>,
        subject_key: String,
        erased: i64,
        evidence: String,
    }
    let rows: Vec<Row> = node
        .handle()
        .query_consistent(
            "SELECT h.claim_id, h.claim, h.subject_key, h.erased, a.evidence
             FROM claim_history h JOIN claim_admission a
               ON a.scope_id = h.scope_id AND a.claim_id = h.claim_id
             WHERE h.scope_id = ?1 ORDER BY h.tx_seq",
            vec![Value::from(&ScopeId::of(&scope))],
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].claim_id, cites_derived.claim.id.to_string());
    assert_eq!((rows[0].erased, &rows[0].claim), (1, &None));
    assert_eq!(rows[0].subject_key, "");
    assert_eq!(rows[0].evidence, "[]");
    assert_eq!(rows[1].erased, 0, "a claim on another memory stays");
    assert!(rows[1].claim.is_some());

    #[derive(serde::Deserialize)]
    struct Marked {
        origin_erased: i64,
    }
    let marked: Vec<Marked> = node
        .handle()
        .query_consistent(
            "SELECT origin_erased FROM memory WHERE scope_id = ?1 AND id = ?2",
            vec![
                Value::from(&ScopeId::of(&scope)),
                Value::from(further.to_string()),
            ],
        )
        .await
        .unwrap();
    assert_eq!(marked[0].origin_erased, 1);
    assert_eq!(erased.marked, 1, "the derivative of the cascaded memory");
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn direct_claim_erasure_is_staged_and_scrubs_admission_evidence() {
    let node = common::node().await;
    let scope = common::scope("traveler");
    let source = capture(&node, &scope, "booking email").await;
    let proposal = proposal(103, source, "booking-three");
    let admitted = admit(&proposal, source);
    append(&node, &proposal, &admitted).await;
    let mut txn = TxnBuilder::new();
    ClaimRepo::stage_erase(&mut txn, &scope, &proposal.claim.subject, proposal.claim.id);
    node.handle().txn(txn.into_statements()).await.unwrap();
    assert!(matches!(
        ClaimRepo::resolve_tombstone(
            &node.handle(),
            &scope,
            &proposal.claim.subject,
            proposal.claim.id,
        )
        .await
        .unwrap(),
        Some(StoredClaim::Tombstone { .. })
    ));
    #[derive(serde::Deserialize)]
    struct Admission {
        evidence: String,
        relations: String,
    }
    let rows: Vec<Admission> = node
        .handle()
        .query_consistent(
            "SELECT evidence, relations FROM claim_admission
             WHERE scope_id = ?1 AND claim_id = ?2",
            vec![
                Value::from(&ScopeId::of(&scope)),
                Value::from(proposal.claim.id.to_string()),
            ],
        )
        .await
        .unwrap();
    assert_eq!(rows[0].evidence, "[]");
    assert_eq!(rows[0].relations, "[]");
    node.shutdown().await;
}

async fn try_retract(
    node: &common::Node,
    target: ClaimId,
    claim: &Claim,
) -> Result<(), rahi_types::Error> {
    let admitted = admit_retraction(
        &claim.scope,
        target,
        "wrong PNR ABC123",
        claim.provenance.clone(),
        Sourcing::User,
    );
    let mut txn = TxnBuilder::new();
    ClaimRepo::stage_retraction(&mut txn, &admitted, &Sub::new("sub-traveler"), at(4))?;
    node.handle().txn(txn.into_statements()).await.map(|_| ())
}

#[derive(serde::Deserialize)]
struct Text {
    text: String,
}

async fn retraction_documents(node: &common::Node, scope: &Scope) -> Vec<String> {
    let rows: Vec<Text> = node
        .handle()
        .query_consistent(
            "SELECT document AS text FROM claim_retraction WHERE scope_id = ?1 ORDER BY tx_seq",
            vec![Value::from(&ScopeId::of(scope))],
        )
        .await
        .unwrap();
    rows.into_iter().map(|row| row.text).collect()
}

/// Neither the reason, the actor, nor the provenance of a retraction.
fn assert_content_free(documents: &[String]) {
    assert_eq!(documents.len(), 1);
    for content in ["ABC123", "sub-traveler", "mail"] {
        assert!(
            !documents[0].contains(content),
            "the retraction still holds {content:?}: {}",
            documents[0]
        );
    }
}

async fn claims_of(node: &common::Node, scope: &Scope, subject: &SubjectRef) -> ClaimHistory {
    ClaimRepo::history(
        &node.handle(),
        scope,
        subject,
        None,
        &TxBound::Sequence(i64::MAX as u64),
        0,
        10,
    )
    .await
    .unwrap()
    .history
}

/// 052 B-4 and B-12: erasing a claim reaches the text of its retraction.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claim_erasure_scrubs_the_retraction_and_history_still_reads() {
    let node = common::node().await;
    let scope = common::scope("traveler");
    let source = capture(&node, &scope, "booking email").await;
    let erased = proposal(106, source, "booking-six");
    append(&node, &erased, &admit(&erased, source)).await;
    let kept = proposal(107, source, "booking-six");
    append(&node, &kept, &admit(&kept, source)).await;
    try_retract(&node, erased.claim.id, &erased.claim)
        .await
        .unwrap();
    let mut txn = TxnBuilder::new();
    ClaimRepo::stage_erase(&mut txn, &scope, &erased.claim.subject, erased.claim.id);
    node.handle().txn(txn.into_statements()).await.unwrap();
    assert_content_free(&retraction_documents(&node, &scope).await);
    let history = claims_of(&node, &scope, &kept.claim.subject).await;
    assert_eq!(history.claims().len(), 1);
    assert!(history.retractions().is_empty());
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn source_erasure_with_cascade_scrubs_the_retraction() {
    let node = common::node().await;
    let scope = common::scope("traveler");
    let source = capture(&node, &scope, "booking email").await;
    let proposal = proposal(108, source, "booking-eight");
    append(&node, &proposal, &admit(&proposal, source)).await;
    try_retract(&node, proposal.claim.id, &proposal.claim)
        .await
        .unwrap();
    Eraser::new()
        .erase(
            &node.handle(),
            &node.ledger,
            &Erasure::new(&scope, source, &authority(), at(10)).cascading(),
        )
        .await
        .unwrap();
    assert_content_free(&retraction_documents(&node, &scope).await);
    assert!(
        claims_of(&node, &scope, &proposal.claim.subject)
            .await
            .claims()
            .is_empty()
    );
    node.shutdown().await;
}

/// 014 B-9, D-17: a retraction left against a tombstone, as one written before
/// the append refused it, is reached by repeating the scope erasure.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_repeated_scope_erasure_reaches_a_later_retraction() {
    let node = common::node().await;
    let scope = common::scope("traveler");
    let source = capture(&node, &scope, "booking email").await;
    let proposal = proposal(109, source, "booking-nine");
    append(&node, &proposal, &admit(&proposal, source)).await;
    let erase = || async {
        Eraser::new()
            .erase_scope(
                &node.handle(),
                &node.ledger,
                &scope,
                &authority(),
                10,
                at(10),
            )
            .await
            .unwrap()
    };
    erase().await;
    let mut txn = TxnBuilder::new();
    txn.push(Statement::with_params(
        "INSERT INTO claim_retraction
         (scope_id, target_claim_id, tx_seq, recorded_at, document) VALUES (?1, ?2, 99, 0, ?3)",
        vec![
            Value::from(&ScopeId::of(&scope)),
            Value::from(proposal.claim.id.to_string()),
            Value::from("wrong PNR ABC123"),
        ],
    ));
    node.handle().txn(txn.into_statements()).await.unwrap();
    erase().await;
    assert!(retraction_documents(&node, &scope).await.is_empty());
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retraction_of_a_missing_or_erased_claim_is_refused_in_the_transaction() {
    let node = common::node().await;
    let scope = common::scope("traveler");
    let source = capture(&node, &scope, "booking email").await;
    let proposal = proposal(110, source, "booking-ten");
    append(&node, &proposal, &admit(&proposal, source)).await;
    let missing = ClaimId::from_uuid(uuid::Uuid::from_u128(999));
    assert!(
        try_retract(&node, missing, &proposal.claim).await.is_err(),
        "a missing target was accepted"
    );
    let mut txn = TxnBuilder::new();
    ClaimRepo::stage_erase(&mut txn, &scope, &proposal.claim.subject, proposal.claim.id);
    node.handle().txn(txn.into_statements()).await.unwrap();
    assert!(
        try_retract(&node, proposal.claim.id, &proposal.claim)
            .await
            .is_err(),
        "an erased target was accepted"
    );
    assert!(retraction_documents(&node, &scope).await.is_empty());
    node.shutdown().await;
}

async fn try_append(
    node: &common::Node,
    admitted: &AdmittedClaim,
    claim: &Claim,
) -> Result<(), rahi_types::Error> {
    let item = ClaimAppend {
        admitted,
        valid: ValidTime::Timeless,
        source_time: None,
        source_seq: None,
        valid_time_mode: ValidTimeMode::Timeless,
        supersession: SupersessionRule::ExplicitOnly,
        hostile_content: false,
    };
    let mut txn = TxnBuilder::new();
    ClaimRepo::stage_append(
        &mut txn,
        &ClaimHistory::new(),
        &[item],
        &Sub::new("writer"),
        at(3),
        &work(claim),
    )?;
    node.handle().txn(txn.into_statements()).await.map(|_| ())
}

async fn claim_rows(node: &common::Node, scope: &Scope) -> Vec<String> {
    let rows: Vec<Text> = node
        .handle()
        .query_consistent(
            "SELECT claim_id AS text FROM claim_history WHERE scope_id = ?1 ORDER BY tx_seq",
            vec![Value::from(&ScopeId::of(scope))],
        )
        .await
        .unwrap();
    rows.into_iter().map(|row| row.text).collect()
}

/// 052 B-12: admission judged the source available, and it was erased before
/// the append committed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_append_after_its_source_was_erased_fails() {
    let node = common::node().await;
    let scope = common::scope("traveler");
    for (id, cascade) in [(111, false), (112, true)] {
        let source = capture(&node, &scope, &format!("booking email {id}")).await;
        let proposal = proposal(id, source, "booking-eleven");
        let admitted = admit(&proposal, source);
        let authority = authority();
        let mut erasure = Erasure::new(&scope, source, &authority, at(10));
        erasure.cascade = cascade;
        Eraser::new()
            .erase(&node.handle(), &node.ledger, &erasure)
            .await
            .unwrap();
        assert!(
            try_append(&node, &admitted, &proposal.claim).await.is_err(),
            "cascade {cascade}: a claim on an erased source committed"
        );
    }
    assert!(claim_rows(&node, &scope).await.is_empty());
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_append_citing_a_memory_of_no_or_another_scope_fails() {
    let node = common::node().await;
    let scope = common::scope("traveler");
    let elsewhere = capture(&node, &common::scope("other"), "their email").await;
    for (id, source) in [(113, MemoryId::now_v7()), (114, elsewhere)] {
        let proposal = proposal(id, source, "booking-thirteen");
        assert!(
            try_append(&node, &admit(&proposal, source), &proposal.claim)
                .await
                .is_err(),
            "claim {id} on a source this scope does not hold committed"
        );
    }
    assert!(claim_rows(&node, &scope).await.is_empty());
    node.shutdown().await;
}

/// 052 B-13: the source captured in the claim's own transaction counts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_append_may_cite_a_memory_captured_in_the_same_transaction() {
    let node = common::node().await;
    let scope = common::scope("traveler");
    let memory = common::memory(&scope, "booking email", at(0).get());
    let mut txn = TxnBuilder::new();
    let source = Lifecycle::new()
        .capture(
            &node.handle(),
            &mut txn,
            &common::admit(&memory),
            &common::work(&memory),
        )
        .await
        .unwrap()
        .id();
    let proposal = proposal(115, source, "booking-fifteen");
    let admitted = admit(&proposal, source);
    let item = ClaimAppend {
        admitted: &admitted,
        valid: ValidTime::Timeless,
        source_time: None,
        source_seq: None,
        valid_time_mode: ValidTimeMode::Timeless,
        supersession: SupersessionRule::ExplicitOnly,
        hostile_content: false,
    };
    ClaimRepo::stage_append(
        &mut txn,
        &ClaimHistory::new(),
        &[item],
        &Sub::new("writer"),
        at(3),
        &work(&proposal.claim),
    )
    .unwrap();
    node.handle().txn(txn.into_statements()).await.unwrap();
    assert_eq!(claim_rows(&node, &scope).await.len(), 1);
    node.shutdown().await;
}

fn span(source: MemoryId) -> SourceSpan {
    SourceSpan {
        source,
        part: PartLocator::Body,
        range: SpanRange::new(SpanUnit::Chars, 0, 6).unwrap(),
        digest: ContentDigest {
            algorithm: "HMAC-SHA-256".to_owned(),
            key_id: Hex::new("0f".repeat(16)).unwrap(),
            digest: Hex::new("ab".repeat(32)).unwrap(),
        },
    }
}

/// A claim derived from `source` whose evidence also points into `other`.
fn cites_by_evidence(
    id: u128,
    source: MemoryId,
    other: MemoryId,
) -> (ClaimProposal, AdmittedClaim) {
    let mut proposal = proposal(id, source, "booking-sixteen");
    proposal
        .evidence
        .push(Evidence::SourceSpan { span: span(other) });
    let context = ClaimContext {
        sources: BTreeMap::from([
            (source, SourceState::Available),
            (other, SourceState::Available),
        ]),
        targets: BTreeMap::new(),
    };
    let admitted = match Gate::standard().evaluate_claim(
        &proposal,
        &registry(),
        &AdmissionPolicy::initial(),
        &context,
    ) {
        ClaimVerdict::Admit(value) => *value,
        other => panic!("claim was not admitted: {other:?}"),
    };
    (proposal, admitted)
}

#[derive(serde::Deserialize)]
struct Reached {
    erased: i64,
    origin_erased: i64,
    evidence: String,
}

async fn reached(node: &common::Node, scope: &Scope, id: ClaimId) -> Reached {
    let rows: Vec<Reached> = node
        .handle()
        .query_consistent(
            "SELECT h.erased, h.origin_erased, a.evidence
             FROM claim_history h JOIN claim_admission a
               ON a.scope_id = h.scope_id AND a.claim_id = h.claim_id
             WHERE h.scope_id = ?1 AND h.claim_id = ?2",
            vec![
                Value::from(&ScopeId::of(scope)),
                Value::from(id.to_string()),
            ],
        )
        .await
        .unwrap();
    rows.into_iter().next().unwrap()
}

/// 052 B-12: a source named by an evidence span alone is a source cited.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn erasure_reaches_a_source_cited_only_by_an_evidence_span() {
    let node = common::node().await;
    let scope = common::scope("traveler");
    for (id, cascade) in [(116, false), (117, true)] {
        let source = capture(&node, &scope, &format!("booking email {id}")).await;
        let other = capture(&node, &scope, &format!("seat email {id}")).await;
        let (proposal, admitted) = cites_by_evidence(id, source, other);
        try_append(&node, &admitted, &proposal.claim).await.unwrap();
        let authority = authority();
        let mut erasure = Erasure::new(&scope, other, &authority, at(10));
        erasure.cascade = cascade;
        Eraser::new()
            .erase(&node.handle(), &node.ledger, &erasure)
            .await
            .unwrap();
        let row = reached(&node, &scope, proposal.claim.id).await;
        assert_eq!(row.origin_erased, 1, "cascade {cascade}");
        assert_eq!(row.erased, i64::from(cascade), "cascade {cascade}");
        if cascade {
            assert_eq!(row.evidence, "[]");
        }
    }
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_append_whose_evidence_source_was_erased_fails() {
    let node = common::node().await;
    let scope = common::scope("traveler");
    let source = capture(&node, &scope, "booking email").await;
    let other = capture(&node, &scope, "seat email").await;
    let (proposal, admitted) = cites_by_evidence(118, source, other);
    Eraser::new()
        .erase(
            &node.handle(),
            &node.ledger,
            &Erasure::new(&scope, other, &authority(), at(10)),
        )
        .await
        .unwrap();
    assert!(
        try_append(&node, &admitted, &proposal.claim).await.is_err(),
        "a claim with an erased evidence source committed"
    );
    node.shutdown().await;
}

#[derive(Debug, PartialEq, serde::Deserialize)]
struct Attached {
    claim: Option<String>,
    evidence: String,
    relations: String,
    relation: Option<String>,
    retraction: String,
}

/// An erasure that names the wrong subject is not an erasure of this claim.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claim_erasure_under_another_subject_changes_nothing() {
    let node = common::node().await;
    let scope = common::scope("traveler");
    let source = capture(&node, &scope, "booking email").await;
    let proposal = proposal(119, source, "booking-nineteen");
    append(&node, &proposal, &admit(&proposal, source)).await;
    try_retract(&node, proposal.claim.id, &proposal.claim)
        .await
        .unwrap();
    // A relation row and admission columns with something to lose.
    let mut txn = TxnBuilder::new();
    for statement in [
        "INSERT INTO claim_relation (scope_id, from_claim_id, relation_kind, to_kind, to_id,
         tx_seq, recorded_at, authority, document)
         VALUES (?1, ?2, 'supports', 'claim', 'other', 50, 0, 'inferred', 'the relation')",
        "UPDATE claim_admission SET relations = 'the relations'
         WHERE scope_id = ?1 AND claim_id = ?2",
    ] {
        txn.push(Statement::with_params(
            statement,
            vec![
                Value::from(&ScopeId::of(&scope)),
                Value::from(proposal.claim.id.to_string()),
            ],
        ));
    }
    node.handle().txn(txn.into_statements()).await.unwrap();
    let attached = || async {
        let rows: Vec<Attached> = node
            .handle()
            .query_consistent(
                "SELECT h.claim, a.evidence, a.relations, r.document AS relation,
                        t.document AS retraction
                 FROM claim_history h
                 JOIN claim_admission a ON a.claim_id = h.claim_id
                 JOIN claim_relation r ON r.from_claim_id = h.claim_id
                 JOIN claim_retraction t ON t.target_claim_id = h.claim_id
                 WHERE h.scope_id = ?1",
                vec![Value::from(&ScopeId::of(&scope))],
            )
            .await
            .unwrap();
        rows
    };
    let before = attached().await;
    let other = SubjectRef {
        key: SubjectKey::new("someone-else").unwrap(),
        ..proposal.claim.subject.clone()
    };
    let mut txn = TxnBuilder::new();
    ClaimRepo::stage_erase(&mut txn, &scope, &other, proposal.claim.id);
    node.handle().txn(txn.into_statements()).await.unwrap();
    assert_eq!(attached().await, before);
    node.shutdown().await;
}

/// 014 D-20: which claims a cascade reaches is decided when it commits, so a
/// claim appended after the cascade was prepared is erased with the others.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cascade_reaches_a_claim_appended_after_it_was_prepared() {
    let node = common::node().await;
    let scope = common::scope("traveler");
    let source = capture(&node, &scope, "booking email").await;
    let derived = capture_from(&node, &scope, "a summary of the email", vec![source]).await;
    let prepared = Eraser::new()
        .prepare_erase(&node.handle(), &scope, source, true, &authority(), at(10))
        .await
        .unwrap();
    for (id, cited) in [(120, source), (121, derived)] {
        let late = proposal(id, cited, "booking-late");
        append(&node, &late, &admit(&late, cited)).await;
    }
    let mut txn = TxnBuilder::new();
    Eraser::stage_erase(&mut txn, prepared).unwrap();
    node.handle().txn(txn.into_statements()).await.unwrap();
    let live: Vec<Text> = node
        .handle()
        .query_consistent(
            "SELECT claim_id AS text FROM claim_history WHERE scope_id = ?1
             AND (erased = 0 OR claim IS NOT NULL)",
            vec![Value::from(&ScopeId::of(&scope))],
        )
        .await
        .unwrap();
    assert!(live.is_empty());
    node.shutdown().await;
}

/// 052 B-6, B-12, D-20: a retraction can cite a memory its claim does not. A
/// cascade from that memory removes the retraction's text and leaves the claim
/// retracted; without a cascade the retraction is left as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cascade_clears_a_retraction_citing_the_memory_and_keeps_it_in_force() {
    let node = common::node().await;
    let scope = common::scope("traveler");
    let source = capture(&node, &scope, "booking email").await;
    let proposal = proposal(122, source, "booking-retracted");
    append(&node, &proposal, &admit(&proposal, source)).await;

    let mut expected = Vec::new();
    for (index, by_span, cascade) in [(0, false, true), (1, true, true), (2, false, false)] {
        let cited = capture(&node, &scope, &format!("cancellation email {index}")).await;
        let mut provenance = Provenance::captured(
            SourceRef::new(SourceSystem::new("mail").unwrap()).with_external_id("msg-ABC123"),
            at(0),
            at(1),
        );
        if by_span {
            provenance.spans.push(span(cited));
        } else {
            provenance.derived_from.push(cited);
        }
        let admitted = admit_retraction(
            &scope,
            proposal.claim.id,
            "the email says PNR ABC123 was cancelled",
            provenance,
            Sourcing::User,
        );
        let mut txn = TxnBuilder::new();
        ClaimRepo::stage_retraction(&mut txn, &admitted, &Sub::new("sub-traveler"), at(4)).unwrap();
        node.handle().txn(txn.into_statements()).await.unwrap();
        expected.push((cited, cascade));
    }
    // A damaged row, which no read of this claim meets, stops no cascade.
    node.handle()
        .txn(vec![Statement::with_params(
            "INSERT INTO claim_retraction
             (scope_id, target_claim_id, tx_seq, recorded_at, document)
             VALUES (?1, 'none', 99, 0, 'not json')",
            vec![Value::from(&ScopeId::of(&scope))],
        )])
        .await
        .unwrap();
    let before = claims_of(&node, &scope, &proposal.claim.subject).await;

    let authority = authority();
    for (cited, cascade) in &expected {
        let mut erasure = Erasure::new(&scope, *cited, &authority, at(10));
        erasure.cascade = *cascade;
        Eraser::new()
            .erase(&node.handle(), &node.ledger, &erasure)
            .await
            .unwrap();
    }

    let documents = retraction_documents(&node, &scope).await;
    for (document, (_, cascade)) in documents.iter().zip(&expected) {
        for content in ["ABC123", "mail", &"ab".repeat(32)] {
            assert!(
                !cascade || !document.contains(content),
                "the retraction still holds {content:?}: {document}"
            );
        }
        assert_eq!(document.contains("cancelled"), !cascade, "{document}");
    }
    let after = claims_of(&node, &scope, &proposal.claim.subject).await;
    assert_eq!(after.claims().len(), 1, "the claim itself is not erased");
    assert_eq!(after.retractions().len(), 3, "each retraction is in force");
    for (kept, was) in after.retractions().iter().zip(before.retractions()) {
        assert_eq!(
            (kept.target, &kept.by, kept.tx),
            (was.target, &was.by, was.tx)
        );
    }
    node.shutdown().await;
}

/// 052 D-21: a retraction, like a claim, cannot cite a memory that was erased
/// or never here. Its text could quote what an erasure has already removed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retraction_citing_an_erased_memory_is_refused_in_the_transaction() {
    let node = common::node().await;
    let scope = common::scope("traveler");
    let source = capture(&node, &scope, "booking email").await;
    let proposal = proposal(123, source, "booking-late-retraction");
    append(&node, &proposal, &admit(&proposal, source)).await;
    let gone = capture(&node, &scope, "cancellation email").await;
    let live = capture(&node, &scope, "second cancellation email").await;
    Eraser::new()
        .erase(
            &node.handle(),
            &node.ledger,
            &Erasure::new(&scope, gone, &authority(), at(10)),
        )
        .await
        .unwrap();
    let elsewhere = capture(&node, &common::scope("someone-else"), "their email").await;
    for (cited, accepted) in [(gone, false), (elsewhere, false), (live, true)] {
        for by_span in [false, true] {
            let mut provenance = Provenance::captured(
                SourceRef::new(SourceSystem::new("mail").unwrap()),
                at(0),
                at(1),
            );
            if by_span {
                provenance.spans.push(span(cited));
            } else {
                provenance.derived_from.push(cited);
            }
            let admitted = admit_retraction(
                &scope,
                proposal.claim.id,
                "the email says so",
                provenance,
                Sourcing::User,
            );
            let mut txn = TxnBuilder::new();
            ClaimRepo::stage_retraction(&mut txn, &admitted, &Sub::new("sub-traveler"), at(11))
                .unwrap();
            let outcome = node.handle().txn(txn.into_statements()).await;
            assert_eq!(outcome.is_ok(), accepted, "by span: {by_span}");
        }
    }
    assert_eq!(retraction_documents(&node, &scope).await.len(), 2);
    node.shutdown().await;
}

/// 052 D-21 reads the cited ids out of the stored document. No span can lack
/// its source there: such a retraction does not exist as a value.
#[test]
fn a_retraction_with_a_span_without_a_source_cannot_be_built() {
    let mut provenance = Provenance::captured(
        SourceRef::new(SourceSystem::new("mail").unwrap()),
        at(0),
        at(1),
    );
    provenance.spans.push(span(MemoryId::now_v7()));
    let whole = serde_json::to_value(&provenance).unwrap();
    assert!(serde_json::from_value::<Provenance>(whole.clone()).is_ok());
    let mut missing = whole.clone();
    missing["spans"][0]
        .as_object_mut()
        .unwrap()
        .remove("source")
        .unwrap();
    let mut null = whole;
    null["spans"][0]["source"] = serde_json::Value::Null;
    for document in [missing, null] {
        assert!(serde_json::from_value::<Provenance>(document).is_err());
    }
}

async fn try_propose(
    node: &common::Node,
    proposal: &ClaimProposal,
) -> Result<(), rahi_types::Error> {
    let mut txn = TxnBuilder::new();
    ClaimProposalRepo::stage_append(&mut txn, proposal).unwrap();
    node.handle().txn(txn.into_statements()).await.map(|_| ())
}

/// How many proposals of the scope hold the value every claim here states.
async fn values_held(node: &common::Node, scope: &Scope) -> u64 {
    common::count(
        node,
        "SELECT COUNT(*) AS count FROM claim_proposal
         WHERE scope_id = ?1 AND document LIKE '%PNR-SENSITIVE%'",
        vec![Value::from(&ScopeId::of(scope))],
    )
    .await
}

/// 051 B-2, D-10: a proposal's content goes with the memory it cites, by
/// derivation or by a span, whether or not the erasure cascades.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn erasing_a_source_removes_the_content_of_its_proposals() {
    let node = common::node().await;
    let scope = common::scope("traveler");
    for (id, cascade) in [(130, false), (140, true)] {
        let source = capture(&node, &scope, &format!("booking email {id}")).await;
        let other = capture(&node, &scope, &format!("seat email {id}")).await;
        let summary = format!("a summary {id}");
        let derived = capture_from(&node, &scope, &summary, vec![other]).await;
        let (by_span, admitted) = cites_by_evidence(id, source, other);
        let by_derivation = proposal(id + 1, other, "booking-other");
        let of_derived = proposal(id + 2, derived, "booking-derived");
        let unrelated = proposal(id + 3, source, "booking-unrelated");
        for proposal in [&by_span, &by_derivation, &of_derived, &unrelated] {
            try_propose(&node, proposal).await.unwrap();
        }
        try_append(&node, &admitted, &by_span.claim).await.unwrap();

        let authority = authority();
        let mut erasure = Erasure::new(&scope, other, &authority, at(10));
        erasure.cascade = cascade;
        Eraser::new()
            .erase(&node.handle(), &node.ledger, &erasure)
            .await
            .unwrap();
        let held = async |proposal: &ClaimProposal| {
            ClaimProposalRepo::get(&node.handle(), &scope, proposal.id)
                .await
                .unwrap()
        };
        assert_eq!(held(&by_span).await, None, "cascade {cascade}");
        assert_eq!(held(&by_derivation).await, None, "cascade {cascade}");
        // The derived memory goes only when the erasure cascades.
        assert_eq!(held(&of_derived).await.is_none(), cascade);
        assert_eq!(held(&unrelated).await, Some(unrelated.clone()));
        let row = reached(&node, &scope, by_span.claim.id).await;
        assert_eq!(row.evidence, "[]", "cascade {cascade}");
        let rows = "SELECT COUNT(*) AS count FROM claim_proposal WHERE scope_id = ?1
            AND proposal_id = ?2 AND claim_id = ?3 AND predicate = 'travel:booking.locator@1'";
        let kept = vec![
            Value::from(&ScopeId::of(&scope)),
            Value::from(by_span.id.to_string()),
            Value::from(by_span.claim.id.to_string()),
        ];
        assert_eq!(common::count(&node, rows, kept).await, 1);

        // None arrives after the erasure.
        let late = proposal(id + 4, other, "booking-late");
        assert!(try_propose(&node, &late).await.is_err());
    }
    // Two unrelated ones, and the one whose derived source stands.
    assert_eq!(values_held(&node, &scope).await, 3);
    node.shutdown().await;
}

/// 051 D-10: erasing a claim removes the content of the proposal it came from.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn erasing_a_claim_removes_the_content_of_its_proposal() {
    let node = common::node().await;
    let scope = common::scope("traveler");
    let source = capture(&node, &scope, "booking email").await;
    let proposal = proposal(150, source, "booking-direct");
    let admitted = admit(&proposal, source);
    try_propose(&node, &proposal).await.unwrap();
    append(&node, &proposal, &admitted).await;
    let mut wrong = proposal.claim.subject.clone();
    wrong.key = SubjectKey::new("another").unwrap();
    for (subject, left) in [(&wrong, 1), (&proposal.claim.subject, 0)] {
        let mut txn = TxnBuilder::new();
        ClaimRepo::stage_erase(&mut txn, &scope, subject, proposal.claim.id);
        node.handle().txn(txn.into_statements()).await.unwrap();
        assert_eq!(values_held(&node, &scope).await, left);
    }
    node.shutdown().await;
}
