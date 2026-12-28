//! What a request asks for (spec 045 B-3).
//!
//! A [`RequestContent`] is one revision's worth: who owns it, whom it is for,
//! what is wanted and when that is done. It gives nobody permission to do the
//! work. How a request moves between its states is not here: the store owns
//! those rules.

use std::collections::BTreeSet;

use rahi_types::UnixSeconds;
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};

use crate::actor::ActorId;
use crate::claim_time::{checked_string, closed_vocabulary};
use crate::coordination::{MAX_ITEMS, RecipientRef, RequestRef, at_most, checked_recipients};
use crate::coordination_evidence::{EvidenceRef, checked_text};
use crate::error::{Result, TypeError, validate_key};

closed_vocabulary! {
    /// How soon the owner wants it. It orders attention and permits nothing.
    RequestPriority, "priority", REQUEST_PRIORITIES {
        /// When there is time.
        Low => "low",
        /// In turn.
        Normal => "normal",
        /// Before the rest.
        High => "high",
        /// Now.
        Urgent => "urgent",
    }
}

checked_string! {
    /// An acceptance criterion, within its request.
    CriterionId, "acceptance.id", validate_key
}

/// One thing that has to hold for the request to be done.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Criterion {
    /// Its name in the request.
    pub id: CriterionId,
    /// What has to hold.
    pub text: String,
    /// Whether a person has to decide it.
    #[serde(default)]
    pub human_decision: bool,
}

/// The fields of a request, before they are checked together.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RequestParts {
    /// Who asks.
    pub owner: ActorId,
    /// Whom it is for. They may name one repository between them.
    pub recipients: Vec<RecipientRef>,
    /// What it is about.
    pub subject: String,
    /// The revision of the subject that it starts from.
    pub baseline: EvidenceRef,
    /// What is wanted.
    pub requested_result: String,
    /// When it is done.
    pub acceptance: Vec<Criterion>,
    /// How soon.
    pub priority: RequestPriority,
    /// By when, if there is a date.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline: Option<UnixSeconds>,
    /// The exact revisions of other requests that it waits for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<RequestRef>,
    /// What evidence a report has to bring.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence_needed: Vec<String>,
    /// Whether a principal that is not a person may resolve it.
    #[serde(default)]
    pub machine_resolvable: bool,
    /// The closed request that this one takes up again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follows: Option<RequestRef>,
}

/// A request whose fields agree with each other.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct RequestContent(RequestParts);

impl RequestContent {
    /// Check `parts` together.
    ///
    /// # Errors
    ///
    /// [`TypeError::MissingField`] without a recipient or a criterion;
    /// [`TypeError::Invalid`] for a field out of shape, a list that is too long
    /// or repeats an entry, recipients in more than one repository, a baseline
    /// that can change, or a request that a machine may resolve although a
    /// person has to decide a criterion.
    pub fn new(parts: RequestParts) -> Result<Self> {
        for (field, missing) in [
            ("recipients", parts.recipients.is_empty()),
            ("acceptance", parts.acceptance.is_empty()),
        ] {
            if missing {
                return Err(TypeError::MissingField {
                    field,
                    context: "a request",
                });
            }
        }
        at_most("recipients", parts.recipients.len(), MAX_ITEMS)?;
        at_most("acceptance", parts.acceptance.len(), MAX_ITEMS)?;
        at_most("dependencies", parts.dependencies.len(), MAX_ITEMS)?;
        at_most("evidenceNeeded", parts.evidence_needed.len(), MAX_ITEMS)?;
        checked_recipients(&parts.recipients)?;
        checked_text("subject", &parts.subject)?;
        checked_text("requestedResult", &parts.requested_result)?;
        for criterion in &parts.acceptance {
            checked_text("acceptance.text", &criterion.text)?;
        }
        for needed in &parts.evidence_needed {
            checked_text("evidenceNeeded", needed)?;
        }
        parts.baseline.check()?;

        let repeats = |count: usize, len: usize| count != len;
        let recipients = &parts.recipients;
        let repeated = recipients
            .iter()
            .enumerate()
            .any(|(at, one)| recipients.iter().take(at).any(|before| before == one));
        let criteria: BTreeSet<_> = parts.acceptance.iter().map(|one| &one.id).collect();
        let waits_for: BTreeSet<_> = parts.dependencies.iter().map(|one| &one.id).collect();
        let repositories: BTreeSet<_> = recipients
            .iter()
            .filter_map(|one| one.repository.as_ref())
            .collect();
        for (field, wrong, reason) in [
            ("recipients", repeated, "names one twice"),
            (
                "recipients",
                repositories.len() > 1,
                "names more than one repository; each needs a request of its own",
            ),
            (
                "acceptance.id",
                repeats(criteria.len(), parts.acceptance.len()),
                "is used twice",
            ),
            (
                "dependencies",
                repeats(waits_for.len(), parts.dependencies.len()),
                "names one request twice",
            ),
            (
                "baseline",
                parts.baseline.is_mutable(),
                "can change, so it is no revision to start from",
            ),
            (
                "machineResolvable",
                parts.machine_resolvable && parts.acceptance.iter().any(|one| one.human_decision),
                "contradicts a criterion that a person has to decide",
            ),
        ] {
            if wrong {
                return Err(TypeError::Invalid {
                    field,
                    reason: reason.to_owned(),
                });
            }
        }
        Ok(Self(parts))
    }

    /// The fields.
    #[must_use]
    pub const fn parts(&self) -> &RequestParts {
        &self.0
    }

    /// Whether a person has to decide any criterion.
    #[must_use]
    pub fn needs_human(&self) -> bool {
        self.0.acceptance.iter().any(|one| one.human_decision)
    }
}

impl<'de> Deserialize<'de> for RequestContent {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> core::result::Result<Self, D::Error> {
        Self::new(RequestParts::deserialize(deserializer)?).map_err(D::Error::custom)
    }
}
