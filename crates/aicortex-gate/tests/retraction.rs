//! Who may retract a claim, and which (spec 051 B-15, FR-012).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use aicortex_gate::{
    ClaimContext, ClaimReason, Gate, KIND_RETRACTION_ADMIT, KIND_RETRACTION_REFUSE,
    RetractionRequest, RetractionVerdict, SourceState, TargetFacts, import_approvals,
    retraction_entry,
};
use aicortex_types::{
    Actor, ActorId, AgentOrigin, AuthorityLevel, ClaimId, Evidence, ExtractorVersion, MediaDigest,
    MemoryId, Provenance, Scope, SourceRef, SourceSystem, Sourcing,
};
use rahi_types::{Sub, UnixSeconds};

const OWNER: &str = "sub-owner";
const SOURCINGS: [Sourcing; 3] = [Sourcing::User, Sourcing::Seed, Sourcing::Supplier];

fn id(name: &str) -> ActorId {
    ActorId::new(name).unwrap()
}

fn provenance() -> Provenance {
    let at = UnixSeconds::new(1_000);
    Provenance::captured(SourceRef::new(SourceSystem::new("test").unwrap()), at, at)
}

fn request(by: Actor) -> RetractionRequest {
    RetractionRequest {
        scope: Scope::personal(Sub::new(OWNER)),
        target: ClaimId::now_v7(),
        reason: "I no longer hold this".to_owned(),
        by,
        provenance: provenance(),
    }
}

fn context(request: &RetractionRequest, sourcing: Sourcing) -> ClaimContext {
    ClaimContext {
        targets: [(
            request.target,
            TargetFacts {
                scope: request.scope.clone(),
                authority: AuthorityLevel::Extracted,
                sourcing,
                import_approvals: Vec::new(),
            },
        )]
        .into(),
        ..ClaimContext::default()
    }
}

fn refusal(request: &RetractionRequest, context: &ClaimContext) -> ClaimReason {
    match Gate::default().evaluate_retraction(request, context) {
        RetractionVerdict::Refuse(reason) => reason,
        RetractionVerdict::Admit(_) => panic!("admitted"),
    }
}

fn denied(rule: &'static str) -> ClaimReason {
    ClaimReason::PolicyDenied { rule }
}

#[test]
fn b15_the_owner_retracts_what_rests_on_their_word_or_a_seed() {
    let request = request(Actor::human(id(OWNER)));
    for sourcing in SOURCINGS {
        let verdict = Gate::default().evaluate_retraction(&request, &context(&request, sourcing));
        match (sourcing, verdict) {
            (Sourcing::User | Sourcing::Seed, RetractionVerdict::Admit(admitted)) => {
                assert_eq!(admitted.request(), &request);
                assert_eq!(admitted.sourcing(), sourcing);
            }
            (Sourcing::Supplier, RetractionVerdict::Refuse(reason)) => {
                assert_eq!(reason, denied("retraction_of_a_supplier_claim"));
            }
            other => panic!("{other:?}"),
        }
    }
}

/// B-15: of the claims that are not the owner's own, only an imported one that
/// the owner approved. Another's approval does not count.
#[test]
fn b15_the_owner_retracts_an_imported_claim_they_approved() {
    let request = request(Actor::human(id(OWNER)));
    let retracts = |approvals: &[&str]| {
        let mut facts = context(&request, Sourcing::Supplier);
        facts
            .targets
            .get_mut(&request.target)
            .unwrap()
            .import_approvals = approvals.iter().map(|by| Sub::new(*by)).collect();
        Gate::default().evaluate_retraction(&request, &facts)
    };
    for approvals in [&[OWNER][..], &["sub-other", OWNER]] {
        assert!(matches!(retracts(approvals), RetractionVerdict::Admit(_)));
    }
    for approvals in [&[][..], &["sub-other"]] {
        assert_eq!(
            retracts(approvals),
            RetractionVerdict::Refuse(denied("retraction_of_a_supplier_claim"))
        );
    }
}

/// B-16: an approval is an import's only when an archive stated the claim.
#[test]
fn b16_an_approval_counts_only_beside_an_archives_statement() {
    let review: Evidence = serde_json::from_value(serde_json::json!({
        "kind": "review_approval", "by": OWNER, "decision": "claims.review-0001"
    }))
    .unwrap();
    let archive = Evidence::ArchiveStatement {
        archive: MediaDigest::parse(format!("sha256:{}", "ab".repeat(32))).unwrap(),
        authority: AuthorityLevel::UserAsserted,
    };
    assert!(import_approvals(&[]).is_empty());
    assert!(import_approvals(std::slice::from_ref(&review)).is_empty());
    assert!(import_approvals(std::slice::from_ref(&archive)).is_empty());
    assert_eq!(import_approvals(&[archive, review]), [Sub::new(OWNER)]);
}

#[test]
fn b15_nobody_else_retracts_anything() {
    let others = [
        Actor::human(id("sub-stranger")),
        Actor::agent(id(OWNER), AgentOrigin::default()),
        Actor {
            kind: aicortex_types::ActorKind::System,
            id: id(OWNER),
            label: None,
        },
        Actor {
            kind: aicortex_types::ActorKind::Import,
            id: id(OWNER),
            label: None,
        },
    ];
    for by in others {
        let request = request(by);
        for sourcing in SOURCINGS {
            // Not even one who approved the import.
            let mut facts = context(&request, sourcing);
            facts
                .targets
                .get_mut(&request.target)
                .unwrap()
                .import_approvals = vec![Sub::new(request.by.id.as_str())];
            assert_eq!(
                refusal(&request, &facts),
                denied("retraction_not_by_the_owner"),
                "{:?}",
                request.by
            );
        }
    }
}

#[test]
fn b15_a_claim_that_is_unknown_or_in_another_scope_is_refused() {
    let request = request(Actor::human(id(OWNER)));
    assert_eq!(
        refusal(&request, &ClaimContext::default()),
        denied("unknown_target")
    );
    let mut elsewhere = context(&request, Sourcing::User);
    elsewhere.targets.get_mut(&request.target).unwrap().scope =
        Scope::personal(Sub::new("sub-stranger"));
    assert_eq!(
        refusal(&request, &elsewhere),
        denied("cross_scope_retraction")
    );
}

#[test]
fn b15_a_cited_memory_must_be_available() {
    let source = MemoryId::now_v7();
    let mut request = request(Actor::human(id(OWNER)));
    request.provenance = provenance().derived(
        vec![source],
        ExtractorVersion {
            name: "test".to_owned(),
            version: "1".to_owned(),
        },
    );
    let mut facts = context(&request, Sourcing::User);
    let unavailable = ClaimReason::SourceUnavailable { source };
    assert_eq!(refusal(&request, &facts), unavailable);
    for state in [SourceState::Quarantined, SourceState::Erased] {
        facts.sources.insert(source, state);
        assert_eq!(refusal(&request, &facts), unavailable);
    }
    facts.sources.insert(source, SourceState::Available);
    assert!(matches!(
        Gate::default().evaluate_retraction(&request, &facts),
        RetractionVerdict::Admit(_)
    ));
}

#[test]
fn b11_b15_a_retractions_decision_names_the_claim_and_never_the_reason() {
    let actor = Sub::new(OWNER);
    let gate = Gate::default();
    let mut request = request(Actor::human(id(OWNER)));
    request.reason = "a sentence nobody else should read".to_owned();
    for (sourcing, kind, refused) in [
        (Sourcing::User, KIND_RETRACTION_ADMIT, false),
        (Sourcing::Supplier, KIND_RETRACTION_REFUSE, true),
    ] {
        let verdict = gate.evaluate_retraction(&request, &context(&request, sourcing));
        let entry = retraction_entry(&verdict, &request, &actor);
        assert_eq!((entry.kind, entry.denied), (kind, refused));
        assert_eq!(entry.actor, actor);
        assert_eq!(entry.payload["claim_id"], request.target.to_string());
        assert_eq!(entry.payload["scope"], request.scope.to_string());
        assert!(!format!("{entry:?}").contains("nobody else"));
    }

    // The detectors read the reason, and what they find is not repeated.
    let token = ["gh", "p_", &"a1B2c3D4e5F6".repeat(3)].concat();
    request.reason = format!("it was {token}");
    let verdict = gate.evaluate_retraction(&request, &context(&request, Sourcing::User));
    let entry = retraction_entry(&verdict, &request, &actor);
    assert_eq!(entry.payload["reason_code"], "secret_detected");
    assert_eq!(entry.payload["reason"]["field"], "reason");
    assert!(!format!("{entry:?}").contains(&token));
}
