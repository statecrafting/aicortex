//! The admission of a retraction (spec 051 B-15): who may withdraw a claim,
//! and which claims can be withdrawn.
//!
//! [`crate::Gate::evaluate_retraction`] is pure, like
//! [`crate::Gate::evaluate_claim`] (B-9), and its output is the only way to an
//! [`AdmittedRetraction`].
//!
//! # Order of evaluation
//!
//! 1. The actor is a person and the owner of the scope.
//! 2. The claim is an admitted claim of that scope.
//! 3. The claim rests on the owner's statement or on an operator seed, or an
//!    imported archive stated it and the owner approved it. Any other
//!    supplier's claim is corrected instead (B-8), so its statement stays.
//! 4. The detectors of 013 over the reason: `SecretDetected`.
//! 5. Every stored source the retraction cites, available:
//!    `SourceUnavailable`.
//!
//! The steps are the required checks of one closed walk (spec 057) under the
//! ids of [`RETRACTION_STEPS`]. Each one passes or refuses: a retraction is
//! never held.

use aicortex_types::{Actor, ClaimId, Provenance, Scope, Sourcing};
use rahi_types::Sub;

use crate::claim_gate::{ClaimContext, ClaimField, ClaimReason, SourceState};
use crate::rules::SecretRules;
use crate::verdict::LedgerEntry;
use crate::walk::{self, Judged, Step, Walked};

/// The decision kind of an admitted retraction (B-11).
pub const KIND_RETRACTION_ADMIT: &str = "claims.retraction.admit";

/// The decision kind of a refused retraction (B-11).
pub const KIND_RETRACTION_REFUSE: &str = "claims.retraction.refuse";

/// A request to withdraw one claim.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetractionRequest {
    /// The scope the claim is in.
    pub scope: Scope,
    /// The claim to withdraw.
    pub target: ClaimId,
    /// Why, in the actor's words.
    pub reason: String,
    /// Who asks.
    pub by: Actor,
    /// Where the request came from, and the memories it rests on.
    pub provenance: Provenance,
}

/// A retraction the gate accepted.
///
/// The only way to one is [`RetractionVerdict::Admit`]: the fields are
/// private and there is no constructor (FR-012).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdmittedRetraction {
    request: RetractionRequest,
    sourcing: Sourcing,
}

impl AdmittedRetraction {
    /// The request, as it was judged.
    #[must_use]
    pub const fn request(&self) -> &RetractionRequest {
        &self.request
    }

    /// Where the withdrawn claim came from.
    #[must_use]
    pub const fn sourcing(&self) -> Sourcing {
        self.sourcing
    }
}

/// What the gate makes of a retraction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RetractionVerdict {
    /// The claim may be withdrawn.
    Admit(Box<AdmittedRetraction>),
    /// It may not.
    Refuse(ClaimReason),
}

/// The check ids of the retraction walk, in registration order.
pub const RETRACTION_STEPS: [&str; 5] = [
    "retraction.owner",
    "retraction.target",
    "retraction.sourcing",
    "retraction.secrets",
    "retraction.sources",
];

#[derive(Clone)]
struct Subject {
    request: RetractionRequest,
    context: ClaimContext,
    secrets: SecretRules,
}

type RetractionStep = Step<Subject, ClaimReason>;

const RETRACTION_WALK: [RetractionStep; 5] = [
    Step {
        id: RETRACTION_STEPS[0],
        judge: owner,
    },
    Step {
        id: RETRACTION_STEPS[1],
        judge: target,
    },
    Step {
        id: RETRACTION_STEPS[2],
        judge: sourcing,
    },
    Step {
        id: RETRACTION_STEPS[3],
        judge: secrets,
    },
    Step {
        id: RETRACTION_STEPS[4],
        judge: sources,
    },
];

const fn denied(rule: &'static str) -> Judged<ClaimReason> {
    Judged::Fault(ClaimReason::PolicyDenied { rule })
}

fn owner(subject: &Subject) -> Judged<ClaimReason> {
    let request = &subject.request;
    if request.by.is_human() && request.by.id.as_str() == request.scope.owner.as_str() {
        Judged::Pass
    } else {
        denied("retraction_not_by_the_owner")
    }
}

fn target(subject: &Subject) -> Judged<ClaimReason> {
    match subject.context.targets.get(&subject.request.target) {
        None => denied("unknown_target"),
        Some(facts) if facts.scope != subject.request.scope => denied("cross_scope_retraction"),
        Some(_) => Judged::Pass,
    }
}

fn sourcing(subject: &Subject) -> Judged<ClaimReason> {
    let request = &subject.request;
    let Some(facts) = subject.context.targets.get(&request.target) else {
        return denied("unknown_target");
    };
    match facts.sourcing {
        Sourcing::User | Sourcing::Seed => Judged::Pass,
        Sourcing::Supplier => {
            let own = |by: &Sub| by.as_str() == request.by.id.as_str();
            if facts.import_approvals.iter().any(own) {
                Judged::Pass
            } else {
                denied("retraction_of_a_supplier_claim")
            }
        }
    }
}

fn secrets(subject: &Subject) -> Judged<ClaimReason> {
    crate::secrets::scan(&subject.request.reason, &subject.secrets).map_or(
        Judged::Pass,
        |finding| {
            Judged::Fault(ClaimReason::SecretDetected {
                field: ClaimField::Reason,
                detector: finding.detector,
                offset: finding.offset,
            })
        },
    )
}

fn sources(subject: &Subject) -> Judged<ClaimReason> {
    let provenance = &subject.request.provenance;
    provenance
        .derived_from
        .iter()
        .chain(provenance.spans.iter().map(|span| &span.source))
        .find(|source| subject.context.sources.get(source) != Some(&SourceState::Available))
        .map_or(Judged::Pass, |source| {
            Judged::Fault(ClaimReason::SourceUnavailable { source: *source })
        })
}

impl crate::Gate {
    /// Judge a retraction (B-15).
    ///
    /// Pure: the store's facts arrive in `context`, read by the caller first,
    /// as for a claim. A target or source it does not name is refused.
    #[must_use]
    pub fn evaluate_retraction(
        &self,
        request: &RetractionRequest,
        context: &ClaimContext,
    ) -> RetractionVerdict {
        let subject = Subject {
            request: request.clone(),
            context: context.clone(),
            secrets: self.rules().secrets.clone(),
        };
        let walked = walk::walk(subject, &RETRACTION_WALK, &RETRACTION_STEPS, |rule| {
            ClaimReason::PolicyDenied { rule }
        });
        match (walked, context.targets.get(&request.target)) {
            (Walked::Pass, Some(facts)) => RetractionVerdict::Admit(Box::new(AdmittedRetraction {
                request: request.clone(),
                sourcing: facts.sourcing,
            })),
            (Walked::Pass, None) => RetractionVerdict::Refuse(ClaimReason::PolicyDenied {
                rule: "unknown_target",
            }),
            (Walked::Hold(reason) | Walked::Fault(reason), _) => RetractionVerdict::Refuse(reason),
        }
    }
}

/// The Decision for a judged retraction (B-11): ids and codes, never the
/// retraction's reason, which is free text.
#[must_use]
pub fn retraction_entry(
    verdict: &RetractionVerdict,
    request: &RetractionRequest,
    actor: &Sub,
) -> LedgerEntry {
    let claim_id = request.target.to_string();
    let scope = request.scope.to_string();
    match verdict {
        RetractionVerdict::Admit(admitted) => LedgerEntry {
            kind: KIND_RETRACTION_ADMIT,
            denied: false,
            actor: actor.clone(),
            reason: "the scope's owner retracted a claim".to_owned(),
            payload: serde_json::json!({
                "claim_id": claim_id,
                "scope": scope,
                "sourcing": admitted.sourcing,
            }),
        },
        RetractionVerdict::Refuse(reason) => LedgerEntry {
            kind: KIND_RETRACTION_REFUSE,
            denied: true,
            actor: actor.clone(),
            reason: reason.sentence(),
            payload: serde_json::json!({
                "claim_id": claim_id,
                "scope": scope,
                "reason_code": reason.code(),
                "reason": reason,
            }),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_walk_registers_every_documented_step_in_order() {
        assert_eq!(walk::step_ids(&RETRACTION_WALK), RETRACTION_STEPS);
    }
}
