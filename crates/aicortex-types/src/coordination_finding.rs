//! What a report says it found, and how well that was checked (spec 045 B-6, B-7,
//! D-14, D-39).
//!
//! A [`Finding`] is one proposition: of one subject, one aspect has one value. It
//! says no more than that. That a pull request is merged says nothing of a spec's
//! status, and a check says nothing of another commit than the one it ran on.
//!
//! An [`Assessment`] keeps four questions apart, and whether the evidence is let in
//! is a fifth answer. What nobody checked is `unknown`. What a verifier said is kept
//! beside what it was read as.

use rahi_types::UnixSeconds;
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};

use crate::claim_time::closed_vocabulary;
use crate::coordination::{CoordinationPayload, MAX_ITEMS, at_most};
use crate::coordination_evidence::{EvidenceRef, checked_text};
use crate::error::{Result, TypeError};

/// The value of anything that is not known: not looked at, not visible any more, or
/// said in words that have no reading here.
pub const UNKNOWN: &str = "unknown";

closed_vocabulary! {
    /// What a finding is about. Each is a proposition of its own (B-6).
    Aspect, "aspect", ASPECTS {
        /// Whether something is there. Losing sight of it is `unknown`; only a
        /// deletion that was seen is `deleted`.
        Existence => "existence",
        /// Where a pull request stands.
        PullRequest => "pull-request",
        /// The status of a spec.
        SpecStatus => "spec-status",
        /// How far a spec is implemented.
        Implementation => "implementation",
        /// Whether something was released.
        Release => "release",
        /// Whether something was deployed.
        Deployment => "deployment",
        /// What a check came to.
        Check => "check",
        /// What an independent verification came to.
        Verification => "verification",
    }
}

impl Aspect {
    /// The values it can have, beside [`UNKNOWN`].
    #[must_use]
    pub const fn values(self) -> &'static [&'static str] {
        match self {
            Self::Existence => &["present", "deleted"],
            Self::PullRequest => &["draft", "open", "merged", "closed"],
            Self::SpecStatus => &["draft", "approved", "superseded", "retired"],
            Self::Implementation => &["pending", "in-progress", "complete", "n-a"],
            Self::Release => &["unreleased", "released", "withdrawn"],
            Self::Deployment => &["not-deployed", "deployed", "rolled-back"],
            Self::Check => &[
                "queued",
                "running",
                "passed",
                "failed",
                "cancelled",
                "skipped",
            ],
            Self::Verification => &["pass", "fail"],
        }
    }

    /// Whether it holds for one commit and for no other. Such a finding names the
    /// commit, and one about another commit neither replaces nor contradicts it.
    #[must_use]
    pub const fn is_of_a_commit(self) -> bool {
        matches!(
            self,
            Self::SpecStatus | Self::Implementation | Self::Check | Self::Verification
        )
    }

    /// Whether the commit settles it for good, so that two different values cannot
    /// both be right, whenever they were seen. A check is of a commit and still
    /// changes while it runs.
    #[must_use]
    pub const fn is_fixed(self) -> bool {
        self.is_of_a_commit() && !matches!(self, Self::Check)
    }
}

/// What a finding is about, by what does not change: never a display name, a branch
/// or an address.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FindingSubject {
    /// The provider's host, or the host of the repository.
    pub host: String,
    /// The repository, by the provider's immutable id or by its canonical identity.
    pub repository: String,
    /// What it is there: a pull request, a spec, a check, a release.
    pub object: String,
    /// Its immutable id.
    pub id: String,
}

/// The fields of a finding, before they are checked together.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FindingParts {
    /// What it is about.
    pub subject: FindingSubject,
    /// Which of its properties.
    pub aspect: Aspect,
    /// What that is: one of [`Aspect::values`], or [`UNKNOWN`].
    pub value: String,
    /// The full id of the commit it holds for, when the aspect is of a commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// Which entries of the event's evidence show it, by position.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<usize>,
    /// What somebody checked of that evidence. Nothing, when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assessment: Option<Assessment>,
}

/// One proposition whose fields agree with each other.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Finding(FindingParts);

fn invalid<T>(field: &'static str, reason: &str) -> Result<T> {
    Err(TypeError::Invalid {
        field,
        reason: reason.to_owned(),
    })
}

pub(crate) fn is_commit(id: &str) -> bool {
    matches!(id.len(), 40 | 64)
        && id
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

impl Finding {
    /// Check the fields.
    ///
    /// # Errors
    ///
    /// [`TypeError::Invalid`] for a field out of shape, a value that the aspect does
    /// not have, or a commit for an aspect that is of none;
    /// [`TypeError::MissingField`] for an aspect of a commit without one.
    pub fn new(parts: FindingParts) -> Result<Self> {
        let FindingSubject {
            host,
            repository,
            object,
            id,
        } = &parts.subject;
        for (field, text) in [
            ("finding.subject.host", host),
            ("finding.subject.repository", repository),
            ("finding.subject.object", object),
            ("finding.subject.id", id),
        ] {
            checked_text(field, text)?;
        }
        if parts.value != UNKNOWN && !parts.aspect.values().contains(&parts.value.as_str()) {
            return invalid("finding.value", "is no value of this aspect");
        }
        match (&parts.commit, parts.aspect.is_of_a_commit()) {
            (None, true) => {
                return Err(TypeError::MissingField {
                    field: "finding.commit",
                    context: "an aspect of a commit",
                });
            }
            (Some(_), false) => {
                return invalid("finding.commit", "is named for an aspect of no commit");
            }
            (Some(commit), true) if !is_commit(commit) => {
                return invalid("finding.commit", "is not a full commit id");
            }
            _ => {}
        }
        at_most("finding.evidence", parts.evidence.len(), MAX_ITEMS)?;
        if let Some(assessment) = &parts.assessment {
            assessment.check()?;
        }
        Ok(Self(parts))
    }

    /// The fields.
    #[must_use]
    pub const fn parts(&self) -> &FindingParts {
        &self.0
    }

    /// Whether the event that carries it has the evidence that it points at, and
    /// that evidence is of the same commit.
    ///
    /// # Errors
    ///
    /// [`TypeError::Invalid`] for a position that the event does not have, or for
    /// evidence of another commit: a check of one head shows nothing of the next.
    pub fn check_in(&self, event: &CoordinationPayload) -> Result<()> {
        for at in &self.0.evidence {
            let Some(evidence) = event.parts().evidence.get(*at) else {
                return invalid("finding.evidence", "points at no evidence of the event");
            };
            let of = match evidence {
                EvidenceRef::Git { commit, .. } => Some(commit),
                EvidenceRef::Provider { head, .. } => head.as_ref(),
                EvidenceRef::Uncommitted { .. } => None,
            };
            if self.0.commit.is_some() && of != self.0.commit.as_ref() {
                return invalid("finding.evidence", "is not of the commit that is named");
            }
        }
        Ok(())
    }

    /// Whether both are about the same thing, so that they can agree or not. Of a
    /// property of a commit, that includes the commit.
    #[must_use]
    pub fn is_comparable(&self, other: &Self) -> bool {
        let (a, b) = (&self.0, &other.0);
        a.subject == b.subject && a.aspect == b.aspect && a.commit == b.commit
    }

    /// Whether they cannot both hold at one time. What is unknown contradicts
    /// nothing.
    #[must_use]
    pub fn contradicts(&self, other: &Self) -> bool {
        self.is_comparable(other)
            && self.0.value != other.0.value
            && self.0.value != UNKNOWN
            && other.0.value != UNKNOWN
    }
}

impl<'de> Deserialize<'de> for Finding {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> core::result::Result<Self, D::Error> {
        Self::new(FindingParts::deserialize(deserializer)?).map_err(D::Error::custom)
    }
}

closed_vocabulary! {
    /// Whether the bytes are those that were meant, and whether who issued them is
    /// trusted.
    Outcome, "outcome", OUTCOMES {
        /// It was checked and holds.
        Pass => "pass",
        /// It was checked and does not.
        Fail => "fail",
        /// It was not checked, or not to an end.
        Unknown => "unknown",
    }
}

closed_vocabulary! {
    /// Whether a signature is there and holds.
    SignatureOutcome, "signature", SIGNATURE_OUTCOMES {
        /// It was checked and holds.
        Pass => "pass",
        /// It was checked and does not.
        Fail => "fail",
        /// There is none.
        Unsigned => "unsigned",
        /// It was not checked, or not to an end.
        Unknown => "unknown",
    }
}

closed_vocabulary! {
    /// Whether the evidence is about the subject that is named.
    BindingOutcome, "subjectBinding", BINDING_OUTCOMES {
        /// It is.
        Pass => "pass",
        /// It is about another.
        Fail => "fail",
        /// Not checked, or the subject that was expected is missing.
        Unknown => "unknown",
        /// Records of this type have no subject.
        NotApplicable => "not-applicable",
    }
}

closed_vocabulary! {
    /// Whether the evidence is let in.
    Admission, "admission", ADMISSIONS {
        /// It is.
        Admit => "admit",
        /// It is not, for the reasons given.
        Refuse => "refuse",
    }
}

/// One answer, with the verifier's own word for it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Assessed<T> {
    /// What it was read as.
    pub outcome: T,
    /// What the verifier said, as it said it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<String>,
}

/// Who checked, with what, and how far.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Verifier {
    /// The program.
    pub name: String,
    /// Its version.
    pub version: String,
    /// What it was asked to do.
    pub verb: String,
    /// The version of the form it answers in.
    pub output_schema: String,
    /// The repository it looked at, at one commit and tree.
    pub looked_at: EvidenceRef,
    /// When.
    pub checked_at: UnixSeconds,
    /// The digest of the bytes it answered with, and its algorithm.
    pub output_digest: String,
    /// The roots it trusted, which come from elsewhere than the evidence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_set: Option<String>,
    /// What it covered.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub coverage: Vec<String>,
    /// Why it stopped before the end.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stop_reasons: Vec<String>,
}

/// What a check of evidence came to: four answers, and whether it is let in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Assessment {
    /// Whether the bytes are those that were meant.
    pub integrity: Assessed<Outcome>,
    /// Whether they are signed, and the signature holds.
    pub signature: Assessed<SignatureOutcome>,
    /// Whether who signed is trusted.
    pub issuer_trust: Assessed<Outcome>,
    /// Whether it is about the subject.
    pub subject_binding: Assessed<BindingOutcome>,
    /// Whether it is let in.
    pub admission: Admission,
    /// Why not. At least one for a refusal, and none otherwise.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reason_codes: Vec<String>,
    /// Who checked.
    pub verifier: Verifier,
}

impl Assessment {
    fn check(&self) -> Result<()> {
        let trusted = self.issuer_trust.outcome == Outcome::Pass;
        if trusted && self.signature.outcome != SignatureOutcome::Pass {
            return invalid(
                "assessment.issuerTrust",
                "passes without a signature that passed",
            );
        }
        if trusted && self.verifier.root_set.is_none() {
            return invalid("assessment.issuerTrust", "passes against no roots");
        }
        let refused = self.admission == Admission::Refuse;
        if refused == self.reason_codes.is_empty() {
            return invalid(
                "assessment.reasonCodes",
                "are given for a refusal and for nothing else",
            );
        }
        let failed = self.integrity.outcome == Outcome::Fail
            || self.signature.outcome == SignatureOutcome::Fail
            || self.issuer_trust.outcome == Outcome::Fail
            || self.subject_binding.outcome == BindingOutcome::Fail;
        if failed && !refused {
            return invalid("assessment.admission", "admits what failed a check");
        }
        let raw = [
            &self.integrity.raw,
            &self.signature.raw,
            &self.issuer_trust.raw,
            &self.subject_binding.raw,
        ];
        for text in raw.into_iter().flatten() {
            checked_text("assessment.raw", text)?;
        }
        let verifier = &self.verifier;
        if !matches!(verifier.looked_at, EvidenceRef::Git { .. }) {
            return invalid("verifier.lookedAt", "is no commit and tree of a repository");
        }
        verifier.looked_at.check()?;
        for (field, text) in [
            ("verifier.name", &verifier.name),
            ("verifier.version", &verifier.version),
            ("verifier.verb", &verifier.verb),
            ("verifier.outputSchema", &verifier.output_schema),
            ("verifier.outputDigest", &verifier.output_digest),
        ] {
            checked_text(field, text)?;
        }
        if let Some(roots) = &verifier.root_set {
            checked_text("verifier.rootSet", roots)?;
        }
        for (field, all) in [
            ("assessment.reasonCodes", &self.reason_codes),
            ("verifier.coverage", &verifier.coverage),
            ("verifier.stopReasons", &verifier.stop_reasons),
        ] {
            at_most(field, all.len(), MAX_ITEMS)?;
            for text in all {
                checked_text(field, text)?;
            }
        }
        Ok(())
    }
}

/// The value of [`Aspect::Verification`] for what `spec-spine verify` says in
/// `report.outcome`. Its exit code says less: a spec that declares nothing exits 0.
/// A word that is not known here is [`UNKNOWN`].
#[must_use]
pub fn spec_spine_verification(outcome: &str) -> &'static str {
    match outcome {
        "passed" => "pass",
        "failed" => "fail",
        _ => UNKNOWN,
    }
}
