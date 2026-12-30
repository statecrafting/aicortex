//! What somebody hands back for a packet (spec 045 B-7, B-9, D-51).
//!
//! A [`Handback`] keeps apart what its sender looked at, changed, ran, left out and only
//! has from others. The revision that it answers is the one that its event names.
//!
//! All of it is the word of one sender. It has no field for "independently verified",
//! because nobody can say that of their own work.

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};

use crate::claim_time::closed_vocabulary;
use crate::coordination::{CoordinationKind, CoordinationPayload, MAX_ITEMS, at_most};
use crate::coordination_evidence::{EvidenceRef, checked_text};
use crate::coordination_finding::is_commit;
use crate::error::{Result, TypeError};

closed_vocabulary! {
    /// How a command ended. One that did not run is skipped, with the reason.
    RunOutcome, "outcome", RUN_OUTCOMES {
        /// It ran and did what it should.
        Passed => "passed",
        /// It ran and did not.
        Failed => "failed",
        /// It ran, and how it ended is not known.
        Unknown => "unknown",
    }
}

/// Something that was changed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Changed {
    /// What.
    pub what: String,
    /// The full id of the commit that has it. Without one it is not committed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
}

/// A command that was run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Executed {
    /// The command, as text. Nothing here runs it.
    pub command: String,
    /// How it ended.
    pub outcome: RunOutcome,
    /// The full id of the commit that it ran on, and it says nothing of another. Without
    /// one it ran on what was not committed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
}

/// Something that was not done.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Skipped {
    /// What.
    pub what: String,
    /// Why.
    pub reason: String,
}

/// Something that the sender has from somebody else and did not check.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Reported {
    /// What was claimed.
    pub what: String,
    /// Who claimed it, by the sender's word.
    pub by: String,
}

/// The fields of a handback, before they are checked together.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HandbackParts {
    /// The repository that was looked at, at one commit and tree.
    pub looked_at: EvidenceRef,
    /// What was looked at there.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inspected: Vec<String>,
    /// What was changed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<Changed>,
    /// What was run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub executed: Vec<Executed>,
    /// What was not done.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<Skipped>,
    /// What others claimed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reported: Vec<Reported>,
}

/// A handback whose fields are in shape.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Handback(HandbackParts);

fn commit(field: &'static str, id: Option<&String>) -> Result<()> {
    if id.is_none_or(|id| is_commit(id)) {
        return Ok(());
    }
    Err(TypeError::Invalid {
        field,
        reason: "is not a full commit id".to_owned(),
    })
}

impl Handback {
    /// Check the fields.
    ///
    /// # Errors
    ///
    /// [`TypeError::Invalid`] for a field out of shape, for more than 64 entries in a
    /// list, and when what was looked at is no commit and tree of a repository.
    pub fn new(parts: HandbackParts) -> Result<Self> {
        if !matches!(parts.looked_at, EvidenceRef::Git { .. }) {
            return Err(TypeError::Invalid {
                field: "handback.lookedAt",
                reason: "is no commit and tree of a repository".to_owned(),
            });
        }
        parts.looked_at.check()?;
        for (field, many) in [
            ("handback.inspected", parts.inspected.len()),
            ("handback.changed", parts.changed.len()),
            ("handback.executed", parts.executed.len()),
            ("handback.skipped", parts.skipped.len()),
            ("handback.reported", parts.reported.len()),
        ] {
            at_most(field, many, MAX_ITEMS)?;
        }
        for what in &parts.inspected {
            checked_text("handback.inspected", what)?;
        }
        for one in &parts.changed {
            checked_text("handback.changed.what", &one.what)?;
            commit("handback.changed.commit", one.commit.as_ref())?;
        }
        for one in &parts.executed {
            checked_text("handback.executed.command", &one.command)?;
            commit("handback.executed.commit", one.commit.as_ref())?;
        }
        for one in &parts.skipped {
            checked_text("handback.skipped.what", &one.what)?;
            checked_text("handback.skipped.reason", &one.reason)?;
        }
        for one in &parts.reported {
            checked_text("handback.reported.what", &one.what)?;
            checked_text("handback.reported.by", &one.by)?;
        }
        Ok(Self(parts))
    }

    /// The fields.
    #[must_use]
    pub const fn parts(&self) -> &HandbackParts {
        &self.0
    }

    /// Whether it may come with an event: only with one that reports work, which names
    /// the revision that it answers.
    ///
    /// # Errors
    ///
    /// [`TypeError::Invalid`] for an event of another kind.
    pub fn check_in(&self, event: &CoordinationPayload) -> Result<()> {
        if event.parts().kind == CoordinationKind::WorkReported {
            return Ok(());
        }
        Err(TypeError::Invalid {
            field: "handback",
            reason: "comes with an event that reports no work".to_owned(),
        })
    }
}

impl<'de> Deserialize<'de> for Handback {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> core::result::Result<Self, D::Error> {
        Self::new(HandbackParts::deserialize(deserializer)?).map_err(D::Error::custom)
    }
}
