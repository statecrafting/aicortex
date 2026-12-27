#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use std::collections::BTreeMap;

use aicortex_claims::{
    AsOf, ClaimHistory, CurrentView, HistoryError, ProjectionError, ProjectionPolicy,
    RegistrySnapshot, SlotState, TxBound, ValidBound, ValidTime, project,
};
use aicortex_gate::{
    AdmissionPolicy, AdmittedClaim, AdmittedRetraction, ClaimContext, ClaimVerdict, Gate,
    KIND_RETRACTION_ADMIT, RetractionRequest, RetractionVerdict, SourceState, TargetFacts,
};
use aicortex_store::{ClaimAdmissionRepo, ClaimAppend, ClaimHistoryPage, ClaimRepo, ScopeId};
use aicortex_types::{
    Actor, ActorId, AuthorityLevel, CivilDate, Claim, ClaimId, ClaimParts, ClaimProposal,
    ClaimValue, EpistemicStatus, Evidence, MediaDigest, Namespace, PredicateRef, PredicateSet,
    ProposalId, ProposedRelation, Provenance, RelationKind, Scope, SourceRef, SourceSystem,
    Sourcing, Stance, SubjectKey, SubjectKind, SubjectRef, SupersessionRule, TimePoint, TimeValue,
    ValidTimeMode, Zone, ZonedTime,
};
use rahi_store::{Envelope, Statement, TxnBuilder, Value};
use rahi_types::{Revision, Sub, UnixSeconds};

fn at(value: u64) -> UnixSeconds {
    UnixSeconds::new(1_800_000_000 + value)
}

fn registry() -> RegistrySnapshot {
    let set: PredicateSet = serde_json::from_str(include_str!(
        "../../aicortex-claims/testdata/registries/travel-v1.json"
    ))
    .unwrap();
    RegistrySnapshot::from_sets([set]).unwrap()
}

fn scope() -> Scope {
    Scope::personal(Sub::new("traveler"))
}

fn proposal(id: u128, value: &str, source: Option<aicortex_types::MemoryId>) -> ClaimProposal {
    let predicate = PredicateRef::parse("travel:booking.locator@1").unwrap();
    let mut provenance = Provenance::captured(
        SourceRef::new(SourceSystem::new("mail").unwrap()),
        at(0),
        at(1),
    );
    if let Some(source) = source {
        provenance.derived_from.push(source);
    }
    ClaimProposal {
        id: ProposalId::from_uuid(uuid::Uuid::from_u128(10_000 + id)),
        claim: Claim::new(ClaimParts {
            id: ClaimId::from_uuid(uuid::Uuid::from_u128(id)),
            scope: scope(),
            subject: SubjectRef {
                namespace: Namespace::new("travel").unwrap(),
                kind: SubjectKind::new("booking").unwrap(),
                key: SubjectKey::new("booking-1").unwrap(),
            },
            predicate,
            value: ClaimValue::Text(value.to_owned()),
            slot: None,
            epistemic: EpistemicStatus::plain(Stance::Asserted).unwrap(),
            provenance,
        }),
        proposer: Actor::human(ActorId::new("traveler").unwrap()),
        evidence: vec![Evidence::UserStatement {
            by: Sub::new("traveler"),
            authority: AuthorityLevel::UserAsserted,
        }],
        relations: Vec::new(),
        proposed_at: at(2),
    }
}

fn admit(proposal: &ClaimProposal, source: Option<aicortex_types::MemoryId>) -> AdmittedClaim {
    let context = ClaimContext {
        sources: source
            .map(|id| BTreeMap::from([(id, aicortex_gate::SourceState::Available)]))
            .unwrap_or_default(),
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
        Some("traveler".to_owned()),
        claim.id.to_string(),
        Revision::new(1),
    )
}

#[derive(serde::Deserialize)]
struct Count {
    count: i64,
}

#[derive(serde::Deserialize)]
struct Document {
    claim: Option<String>,
}

async fn count(store: &rahi_store::StoreHandle, table: &str, scope: &Scope) -> i64 {
    let rows: Vec<Count> = store
        .query_consistent(
            format!("SELECT count(*) AS count FROM {table} WHERE scope_id = ?1"),
            vec![Value::from(&ScopeId::of(scope))],
        )
        .await
        .unwrap();
    rows[0].count
}

async fn claim_document(store: &rahi_store::StoreHandle, id: ClaimId) -> Option<String> {
    let rows: Vec<Document> = store
        .query_consistent(
            "SELECT claim FROM claim_history WHERE scope_id = ?1 AND claim_id = ?2",
            vec![
                Value::from(&ScopeId::of(&scope())),
                Value::from(id.to_string()),
            ],
        )
        .await
        .unwrap();
    rows.into_iter().next().and_then(|row| row.claim)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn append_stages_history_admission_counter_and_outbox_atomically() {
    let fixture = common::Fixture::migrated().await;
    let store = fixture.handle();
    let proposal = proposal(1, "PNR-ONE", None);
    let admitted = admit(&proposal, None);
    let append = ClaimAppend {
        admitted: &admitted,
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
        &[append],
        &Sub::new("writer"),
        at(3),
        &work(&proposal.claim),
    )
    .unwrap();
    store.txn(txn.into_statements()).await.unwrap();

    assert_eq!(count(&store, "claim_history", &scope()).await, 1);
    assert_eq!(count(&store, "claim_admission", &scope()).await, 1);
    assert_eq!(count(&store, "claim_tx_counter", &scope()).await, 1);
    let subject = proposal.claim.subject.clone();
    let page = ClaimRepo::history(
        &store,
        &scope(),
        &subject,
        None,
        &TxBound::Sequence(10),
        0,
        10,
    )
    .await
    .unwrap();
    assert!(page.history.is_bounded_by(&scope(), &subject));
    assert!(page.history.claims()[&proposal.claim.id].hostile_content);

    let other = SubjectRef {
        key: SubjectKey::new("booking-2").unwrap(),
        ..subject
    };
    assert!(
        ClaimRepo::history(
            &store,
            &scope(),
            &other,
            None,
            &TxBound::Sequence(10),
            0,
            10
        )
        .await
        .unwrap()
        .history
        .claims()
        .is_empty()
    );
    fixture.shutdown().await;
}

/// B-2, B-5, D-24: the registry declares how a predicate's claims are timed and
/// superseded, so an append that names another mode or rule is refused.
#[test]
fn an_append_names_the_predicates_registered_mode_and_rule() {
    let proposal = proposal(9, "PNR-NINE", None);
    let admitted = admit(&proposal, None);
    assert_eq!(admitted.valid_time(), ValidTimeMode::Timeless);
    assert_eq!(admitted.supersession(), SupersessionRule::ExplicitOnly);
    let noon = ZonedTime::minute(
        CivilDate::ymd(2026, 10, 3).unwrap(),
        12,
        0,
        Zone::offset(0).unwrap(),
    )
    .unwrap();
    let append = |valid, valid_time_mode, supersession| {
        let mut txn = TxnBuilder::new();
        let result = ClaimRepo::stage_append(
            &mut txn,
            &ClaimHistory::new(),
            &[ClaimAppend {
                admitted: &admitted,
                valid,
                source_time: Some(TimePoint::exact(TimeValue::DateTime(noon.clone()))),
                source_seq: None,
                valid_time_mode,
                supersession,
                hostile_content: false,
            }],
            &Sub::new("writer"),
            at(3),
            &work(&proposal.claim),
        );
        (result, txn.into_statements().len())
    };
    let (registered, staged) = append(
        ValidTime::Timeless,
        ValidTimeMode::Timeless,
        SupersessionRule::ExplicitOnly,
    );
    registered.unwrap();
    assert!(staged > 0);
    // Each of these is consistent in itself: only the registry says no.
    for (valid, mode, rule) in [
        (
            ValidTime::FromSourceTime,
            ValidTimeMode::FromSourceTime,
            SupersessionRule::ExplicitOnly,
        ),
        (
            ValidTime::Timeless,
            ValidTimeMode::Timeless,
            SupersessionRule::BySourceOrder,
        ),
        (
            ValidTime::Timeless,
            ValidTimeMode::Timeless,
            SupersessionRule::Accumulate,
        ),
    ] {
        let (refused, staged) = append(valid, mode, rule);
        let error = refused.unwrap_err().to_string();
        assert!(
            error.contains("does not declare"),
            "{mode:?} {rule:?}: {error}"
        );
        assert_eq!(staged, 0, "{mode:?} {rule:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_caller_transaction_rolls_every_staged_record_back() {
    let fixture = common::Fixture::migrated().await;
    let store = fixture.handle();
    let proposal = proposal(2, "PNR-TWO", None);
    let admitted = admit(&proposal, None);
    let append = ClaimAppend {
        admitted: &admitted,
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
        &[append],
        &Sub::new("writer"),
        at(3),
        &work(&proposal.claim),
    )
    .unwrap();
    txn.push(Statement::new(
        "INSERT INTO table_that_does_not_exist VALUES (1)",
    ));
    assert!(store.txn(txn.into_statements()).await.is_err());
    for table in ["claim_history", "claim_admission", "claim_tx_counter"] {
        assert_eq!(
            count(&store, table, &scope()).await,
            0,
            "{table} survived rollback"
        );
    }
    fixture.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retraction_appends_and_never_changes_the_claim_row() {
    let fixture = common::Fixture::migrated().await;
    let store = fixture.handle();
    let proposal = proposal(3, "PNR-THREE", None);
    let admitted = admit(&proposal, None);
    let append = ClaimAppend {
        admitted: &admitted,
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
        &[append],
        &Sub::new("writer"),
        at(3),
        &work(&proposal.claim),
    )
    .unwrap();
    store.txn(txn.into_statements()).await.unwrap();
    let before = claim_document(&store, proposal.claim.id).await;
    let admitted = admit_retraction(
        &scope(),
        proposal.claim.id,
        "withdrawn",
        proposal.claim.provenance.clone(),
        Sourcing::User,
    );
    let mut txn = TxnBuilder::new();
    let decision =
        ClaimRepo::stage_retraction(&mut txn, &admitted, &Sub::new("traveler"), at(4)).unwrap();
    assert_eq!(decision.kind, KIND_RETRACTION_ADMIT);
    assert_eq!(decision.payload["claim_id"], proposal.claim.id.to_string());
    assert!(!format!("{decision:?}").contains("withdrawn"));
    store.txn(txn.into_statements()).await.unwrap();
    let after = claim_document(&store, proposal.claim.id).await;
    assert_eq!(before, after);
    assert_eq!(count(&store, "claim_history", &scope()).await, 1);
    assert_eq!(count(&store, "claim_retraction", &scope()).await, 1);
    fixture.shutdown().await;
}

/// Append one claim per value in one transaction. `supersedes` pairs name the
/// claim ids a later or earlier item of the batch replaces.
async fn append(store: &rahi_store::StoreHandle, items: &[(u128, &str, Option<u128>)]) {
    let admitted: Vec<AdmittedClaim> = items
        .iter()
        .map(|(id, value, supersedes)| {
            let mut proposal = proposal(*id, value, None);
            let mut context = ClaimContext {
                sources: BTreeMap::new(),
                targets: BTreeMap::new(),
            };
            if let Some(target) = supersedes {
                let target = claim_id(*target);
                proposal.relations.push(ProposedRelation {
                    kind: RelationKind::Supersedes,
                    to: target,
                });
                context.targets.insert(
                    target,
                    TargetFacts {
                        scope: scope(),
                        authority: AuthorityLevel::UserAsserted,
                        sourcing: Sourcing::User,
                        import_approvals: Vec::new(),
                    },
                );
            }
            match Gate::standard().evaluate_claim(
                &proposal,
                &registry(),
                &AdmissionPolicy::initial(),
                &context,
            ) {
                ClaimVerdict::Admit(value) => *value,
                other => panic!("claim was not admitted: {other:?}"),
            }
        })
        .collect();
    append_admitted(store, &admitted).await;
}

async fn append_admitted(store: &rahi_store::StoreHandle, admitted: &[AdmittedClaim]) {
    let batch: Vec<ClaimAppend<'_>> = admitted
        .iter()
        .map(|admitted| ClaimAppend {
            admitted,
            valid: ValidTime::Timeless,
            source_time: None,
            source_seq: None,
            valid_time_mode: ValidTimeMode::Timeless,
            supersession: SupersessionRule::ExplicitOnly,
            hostile_content: false,
        })
        .collect();
    // Targets appended by earlier transactions are read back first.
    let existing = read(store, &TxBound::Sequence(1_000), 0, 500).await.history;
    let mut txn = TxnBuilder::new();
    ClaimRepo::stage_append(
        &mut txn,
        &existing,
        &batch,
        &Sub::new("writer"),
        at(3),
        &work(admitted[0].claim()),
    )
    .unwrap();
    store.txn(txn.into_statements()).await.unwrap();
}

async fn retract(store: &rahi_store::StoreHandle, id: u128) {
    let claim = proposal(id, "unused", None).claim;
    let admitted = admit_retraction(
        &scope(),
        claim.id,
        "withdrawn",
        claim.provenance,
        Sourcing::User,
    );
    let mut txn = TxnBuilder::new();
    ClaimRepo::stage_retraction(&mut txn, &admitted, &Sub::new("traveler"), at(4)).unwrap();
    store.txn(txn.into_statements()).await.unwrap();
}

fn claim_id(id: u128) -> ClaimId {
    ClaimId::from_uuid(uuid::Uuid::from_u128(id))
}

fn subject() -> SubjectRef {
    proposal(1, "unused", None).claim.subject
}

async fn try_read(
    store: &rahi_store::StoreHandle,
    bound: &TxBound,
    after: u64,
    limit: u32,
) -> Result<ClaimHistoryPage, rahi_types::Error> {
    ClaimRepo::history(store, &scope(), &subject(), None, bound, after, limit).await
}

async fn read(
    store: &rahi_store::StoreHandle,
    bound: &TxBound,
    after: u64,
    limit: u32,
) -> ClaimHistoryPage {
    try_read(store, bound, after, limit).await.unwrap()
}

/// Every page of one read, combined the way a caller would.
async fn paged(store: &rahi_store::StoreHandle, bound: &TxBound, limit: u32) -> ClaimHistory {
    let page = read(store, bound, 0, limit).await;
    let (mut history, mut next) = (page.history, page.next_after);
    while let Some(after) = next {
        let page = read(store, bound, after, limit).await;
        history = history.merge(page.history).unwrap();
        next = page.next_after;
    }
    history
}

fn view(history: &ClaimHistory, seq: u64) -> CurrentView {
    project(
        history,
        AsOf {
            knowledge: TxBound::Sequence(seq),
            valid: ValidBound::Instant(TimePoint::exact(TimeValue::DateTime(
                ZonedTime::minute(
                    CivilDate::ymd(2027, 1, 20).unwrap(),
                    12,
                    0,
                    Zone::offset(0).unwrap(),
                )
                .unwrap(),
            ))),
        },
        &ProjectionPolicy::v1(),
    )
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_supersession_across_pages_survives_paging() {
    let fixture = common::Fixture::migrated().await;
    let store = fixture.handle();
    // Claims 2 and 3 are both corrections, so only the relation between
    // them decides.
    append(&store, &[(1, "PNR-FIRST", None)]).await;
    append(&store, &[(2, "PNR-OLD", Some(1))]).await;
    append(&store, &[(3, "PNR-NEW", Some(2))]).await;
    let bound = TxBound::Sequence(3);
    let history = paged(&store, &bound, 1).await;
    let view_of_pages = view(&history, 3);
    let SlotState::Value(winners) = &view_of_pages.slots[0].state else {
        panic!(
            "pages lost the supersession: {:?}",
            view_of_pages.slots[0].state
        )
    };
    assert_eq!(winners[0].claim_id, claim_id(3));
    fixture.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_later_retraction_does_not_change_a_past_knowledge_view() {
    let fixture = common::Fixture::migrated().await;
    let store = fixture.handle();
    append(&store, &[(1, "PNR-ONE", None)]).await;
    let bound = TxBound::Sequence(1);
    let before = view(&read(&store, &bound, 0, 10).await.history, 1);
    retract(&store, 1).await;
    let page = read(&store, &bound, 0, 10).await;
    assert!(
        page.history.retractions().is_empty(),
        "a retraction after the bound was returned"
    );
    assert_eq!(before, view(&page.history, 1));
    fixture.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retraction_of_a_claim_outside_the_bound_does_not_fail_the_read() {
    let fixture = common::Fixture::migrated().await;
    let store = fixture.handle();
    append(&store, &[(1, "PNR-ONE", None)]).await;
    append(&store, &[(2, "PNR-TWO", None)]).await;
    retract(&store, 2).await;
    let page = try_read(&store, &TxBound::Sequence(1), 0, 10).await;
    let other = PredicateRef::parse("travel:booking.status@1").unwrap();
    let filtered = ClaimRepo::history(
        &store,
        &scope(),
        &subject(),
        Some(&other),
        &TxBound::Sequence(3),
        0,
        10,
    )
    .await
    .map(|page| page.history)
    .map_err(|error| error.to_string());
    assert_eq!(filtered, Ok(ClaimHistory::new()));
    assert_eq!(
        page.map(|page| page.history.claims().len())
            .map_err(|error| error.to_string()),
        Ok(1)
    );
    fixture.shutdown().await;
}

/// B-6, 051 B-15: the store refuses a retraction whose claim does not have the
/// sourcing the gate was told, so a stale or wrong fact withdraws nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retraction_judged_on_another_sourcing_is_refused_in_the_transaction() {
    let fixture = common::Fixture::migrated().await;
    let store = fixture.handle();
    append(&store, &[(1, "PNR-ONE", None)]).await;
    for (sourcing, accepted) in [(Sourcing::Seed, false), (Sourcing::User, true)] {
        let provenance = proposal(1, "unused", None).claim.provenance;
        let admitted = admit_retraction(&scope(), claim_id(1), "withdrawn", provenance, sourcing);
        let mut txn = TxnBuilder::new();
        ClaimRepo::stage_retraction(&mut txn, &admitted, &Sub::new("traveler"), at(4)).unwrap();
        let outcome = store.txn(txn.into_statements()).await;
        assert_eq!(outcome.is_ok(), accepted, "{sourcing:?}");
    }
    assert_eq!(count(&store, "claim_retraction", &scope()).await, 1);
    fixture.shutdown().await;
}

/// 051 B-15: a claim an imported archive stated is withdrawn by the owner who
/// approved it. The store reads the approval again, so a fact the gate was told
/// wrongly withdraws nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_imported_claim_is_retracted_by_the_owner_who_approved_it() {
    let fixture = common::Fixture::migrated().await;
    let store = fixture.handle();
    let review = |by: &str| {
        serde_json::from_value::<Evidence>(serde_json::json!({
            "kind": "review_approval", "by": by, "decision": "claims.review-0001"
        }))
        .unwrap()
    };
    let archive = Evidence::ArchiveStatement {
        archive: MediaDigest::parse(format!("sha256:{}", "ab".repeat(32))).unwrap(),
        authority: AuthorityLevel::UserAsserted,
    };
    let said = Evidence::ModelScore {
        model: serde_json::from_value(serde_json::json!({ "name": "m", "version": "1" })).unwrap(),
        score: serde_json::from_value(serde_json::json!(9_000)).unwrap(),
        label: "locator".to_owned(),
    };
    for (id, evidence, accepted) in [
        (1, vec![archive.clone(), review("traveler")], true),
        (2, vec![archive, review("reviewer")], false),
        (3, vec![said, review("traveler")], false),
    ] {
        let mut proposal = proposal(id, "PNR-ONE", None);
        proposal.evidence = evidence;
        append_admitted(&store, &[admit(&proposal, None)]).await;
        let claim = proposal.claim;

        let targets = ClaimAdmissionRepo::targets(&store, &scope(), [claim.id])
            .await
            .unwrap();
        assert_eq!(targets[&claim.id].sourcing, Sourcing::Supplier);
        let request = RetractionRequest {
            scope: scope(),
            target: claim.id,
            reason: "withdrawn".to_owned(),
            by: Actor::human(ActorId::new("traveler").unwrap()),
            provenance: claim.provenance,
        };
        let mut context = ClaimContext {
            sources: BTreeMap::new(),
            targets,
        };
        let judge = |context: &ClaimContext| match Gate::standard()
            .evaluate_retraction(&request, context)
        {
            RetractionVerdict::Admit(admitted) => Some(*admitted),
            RetractionVerdict::Refuse(_) => None,
        };
        assert_eq!(judge(&context).is_some(), accepted, "claim {id}");

        // Told that the owner approved it, the gate admits all three.
        context.targets.get_mut(&claim.id).unwrap().import_approvals = vec![Sub::new("traveler")];
        let admitted = judge(&context).unwrap();
        let mut txn = TxnBuilder::new();
        ClaimRepo::stage_retraction(&mut txn, &admitted, &Sub::new("traveler"), at(4)).unwrap();
        let outcome = store.txn(txn.into_statements()).await;
        assert_eq!(outcome.is_ok(), accepted, "claim {id}");
    }
    assert_eq!(count(&store, "claim_retraction", &scope()).await, 1);
    let page = read(&store, &TxBound::Sequence(1_000), 0, 500).await;
    assert_eq!(page.history.claims().len(), 3);
    assert_eq!(page.history.retractions().len(), 1);
    fixture.shutdown().await;
}

/// B-5, D-25: a slot ignores the predicate version, so a read by predicate
/// returns the claims of every version, and its pages combine.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_by_predicate_ignores_its_version() {
    let fixture = common::Fixture::migrated().await;
    let store = fixture.handle();
    append(&store, &[(1, "PNR-ONE", None)]).await;
    append(&store, &[(2, "PNR-TWO", None)]).await;
    let first = proposal(1, "unused", None).claim.predicate;
    let mut later = first.clone();
    later.version += 1;
    let (scope, subject, bound) = (scope(), subject(), TxBound::Sequence(2));
    let page = |predicate, after| {
        ClaimRepo::history(&store, &scope, &subject, Some(predicate), &bound, after, 1)
    };
    let start = page(&later, 0).await.unwrap();
    let rest = page(&first, start.next_after.unwrap()).await.unwrap();
    let mut history = start.history.merge(rest.history).unwrap();
    if let Some(after) = rest.next_after {
        history = history
            .merge(page(&later, after).await.unwrap().history)
            .unwrap();
    }
    assert_eq!(history.claims().len(), 2);
    assert_eq!(view(&history, 2).slots.len(), 1);
    fixture.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retraction_of_a_claim_on_another_page_does_not_fail_the_read() {
    let fixture = common::Fixture::migrated().await;
    let store = fixture.handle();
    append(&store, &[(1, "PNR-ONE", None)]).await;
    append(&store, &[(2, "PNR-TWO", None)]).await;
    retract(&store, 2).await;
    let page = try_read(&store, &TxBound::Sequence(3), 0, 1).await;
    assert_eq!(
        page.map(|page| page.history.claims().len())
            .map_err(|error| error.to_string()),
        Ok(1)
    );
    fixture.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_page_bounds_retractions_as_well_as_claims() {
    let fixture = common::Fixture::migrated().await;
    let store = fixture.handle();
    append(&store, &[(1, "PNR-ONE", None)]).await;
    for _ in 0..3 {
        retract(&store, 1).await;
    }
    let page = read(&store, &TxBound::Sequence(4), 0, 1).await;
    let records = page.history.claims().len() + page.history.retractions().len();
    assert!(records <= 1, "a page of limit 1 returned {records} records");
    fixture.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn merged_pages_are_the_one_page_history() {
    let fixture = common::Fixture::migrated().await;
    let store = fixture.handle();
    // Claim 1 supersedes claim 2, appended after it in the same transaction,
    // so the relation is on an earlier page than its target.
    append(&store, &[(1, "PNR-A", Some(2)), (2, "PNR-B", None)]).await;
    append(&store, &[(3, "PNR-C", Some(1))]).await;
    retract(&store, 3).await;
    append(&store, &[(4, "PNR-D", None)]).await;
    for seq in 1..=5 {
        let bound = TxBound::Sequence(seq);
        let whole = read(&store, &bound, 0, 500).await;
        assert_eq!(whole.next_after, None);
        assert!(whole.history.is_complete());
        for limit in 1..=5 {
            let history = paged(&store, &bound, limit).await;
            assert_eq!(history, whole.history, "bound {seq}, limit {limit}");
            assert_eq!(view(&history, seq), view(&whole.history, seq));
        }
    }
    let recorded = TxBound::RecordedAt(at(3));
    let history = paged(&store, &recorded, 1).await;
    assert_eq!(history, read(&store, &recorded, 0, 500).await.history);
    assert!(history.retractions().is_empty());
    fixture.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_partial_history_does_not_project_and_only_the_next_page_merges() {
    let fixture = common::Fixture::migrated().await;
    let store = fixture.handle();
    for id in 1..=3 {
        append(&store, &[(id, "PNR", None)]).await;
    }
    let bound = TxBound::Sequence(3);
    let first = read(&store, &bound, 0, 1).await;
    let second = read(&store, &bound, 1, 1).await;
    let third = read(&store, &bound, 2, 1).await;
    let tail = read(&store, &bound, 2, 10).await;
    assert_eq!(tail.next_after, None);
    let as_of = view(&ClaimHistory::new(), 3).as_of;
    for partial in [&first.history, &second.history, &tail.history] {
        assert!(!partial.is_complete());
        assert_eq!(
            project(partial, as_of.clone(), &ProjectionPolicy::v1()),
            Err(ProjectionError::PartialHistory)
        );
    }
    let refused = Err(HistoryError::PagesDoNotFollow);
    // A cursor that does not advance.
    for next in [1, 2] {
        let page = ClaimHistory::page(String::new(), 2, Some(next), vec![], vec![], vec![]);
        assert_eq!(page, refused);
    }
    // A gap, a repeat, another bound, and a history that is not a page.
    assert_eq!(first.history.clone().merge(third.history), refused);
    assert_eq!(first.history.clone().merge(first.history.clone()), refused);
    let other = read(&store, &TxBound::Sequence(2), 1, 1).await;
    assert_eq!(first.history.clone().merge(other.history), refused);
    assert_eq!(ClaimHistory::new().merge(second.history), refused);
    fixture.shutdown().await;
}
