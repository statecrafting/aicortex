//! Append-only claim history, independent of storage and arrival order.

use core::fmt;
use std::collections::{BTreeMap, BTreeSet};

use aicortex_types::{
    Actor, AuthorityLevel, Claim, ClaimId, ClaimRelation, Interval, ProposalId, Provenance,
    RelationKind, RelationTarget, Scope, SlotKey, Sourcing, SubjectRef, SupersessionRule,
    TimePoint, ValidTimeMode,
};
use rahi_types::UnixSeconds;
use serde::{Deserialize, Serialize};

/// A source-owned revision number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SourceSeq(pub u64);

/// Transaction time assigned by the store.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TxStamp {
    /// Gap-free sequence within one scope.
    pub seq: u64,
    /// Store wall time for the commit.
    pub recorded_at: UnixSeconds,
}

/// How the claim's validity is represented.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "interval", rename_all = "snake_case")]
pub enum ValidTime {
    /// The source stated an interval.
    Explicit(Box<Interval>),
    /// Valid from the source-declared time until superseded.
    FromSourceTime,
    /// Not limited by valid time.
    Timeless,
}

impl ValidTime {
    /// Whether this representation matches a predicate's registered mode.
    #[must_use]
    pub const fn matches(&self, mode: ValidTimeMode) -> bool {
        matches!(
            (self, mode),
            (Self::Explicit(_), ValidTimeMode::Explicit)
                | (Self::FromSourceTime, ValidTimeMode::FromSourceTime)
                | (Self::Timeless, ValidTimeMode::Timeless)
        )
    }
}

/// The immutable admission identity retained with history.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdmissionRef {
    /// Proposal accepted by the gate.
    pub proposal: ProposalId,
    /// Admission policy id.
    pub policy_id: String,
    /// Admission policy version.
    pub policy_version: u32,
    /// Whether the evidence came from the user, a seed, or a supplier.
    pub sourcing: Sourcing,
}

/// One admitted claim and the three time axes needed to project it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimRecord {
    /// Typed claim content and provenance.
    pub claim: Claim,
    /// Valid-time representation.
    pub valid: ValidTime,
    /// Time declared by the source.
    pub source_time: Option<TimePoint>,
    /// Revision declared by the source.
    pub source_seq: Option<SourceSeq>,
    /// Store-assigned transaction time.
    pub tx: TxStamp,
    /// Authority assigned at admission.
    pub authority: AuthorityLevel,
    /// Immutable admission reference and sourcing class.
    pub admission: AdmissionRef,
    /// Registered supersession behavior frozen at append.
    pub supersession: SupersessionRule,
    /// Classification retained so egress can frame hostile content.
    pub hostile_content: bool,
    /// The source observation was erased without cascading this claim.
    pub origin_erased: bool,
}

impl ClaimRecord {
    /// Validate the time representation against the registered predicate.
    ///
    /// # Errors
    ///
    /// [`HistoryError::InvalidValidTime`] when the mode differs, or a
    /// source-time mode has no source time.
    pub fn validate_time(&self, mode: ValidTimeMode) -> Result<(), HistoryError> {
        if !self.valid.matches(mode)
            || matches!(self.valid, ValidTime::FromSourceTime) && self.source_time.is_none()
        {
            return Err(HistoryError::InvalidValidTime(self.claim.id));
        }
        Ok(())
    }

    /// The slot whose history this record participates in.
    #[must_use]
    pub fn slot_id(&self) -> SlotId {
        SlotId::of(&self.claim)
    }
}

/// A stable slot identity. It deliberately includes scope and subject.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SlotId {
    /// Scope text.
    pub scope: String,
    /// Subject namespace.
    pub subject_namespace: String,
    /// Subject kind.
    pub subject_kind: String,
    /// Subject key.
    pub subject_key: String,
    /// Predicate namespace.
    pub predicate_namespace: String,
    /// Predicate name. The version a claim was written under is not part of
    /// the slot (spec 052 B-5, D-25).
    pub predicate_name: String,
    /// Slot key for cardinality-many predicates.
    pub slot: Option<SlotKey>,
}

impl SlotId {
    /// Build the identity from a claim.
    #[must_use]
    pub fn of(claim: &Claim) -> Self {
        Self {
            scope: claim.scope.to_string(),
            subject_namespace: claim.subject.namespace.to_string(),
            subject_kind: claim.subject.kind.to_string(),
            subject_key: claim.subject.key.to_string(),
            predicate_namespace: claim.predicate.namespace.to_string(),
            predicate_name: claim.predicate.name.to_string(),
            slot: claim.slot.clone(),
        }
    }
}

/// An appended relation with the authority and transaction bound that govern it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryRelation {
    /// The typed relation.
    pub relation: ClaimRelation,
    /// Authority at which it was admitted.
    pub authority: AuthorityLevel,
    /// Transaction time of the append.
    pub tx: TxStamp,
}

/// An appended retraction. The target claim remains unchanged.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Retraction {
    /// Claim being retracted.
    pub target: ClaimId,
    /// Stable reason text.
    pub reason: String,
    /// Actor responsible.
    pub by: Actor,
    /// Provenance for the act.
    pub provenance: Provenance,
    /// Transaction time of the append.
    pub tx: TxStamp,
}

/// Refusals while building an in-memory history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryError {
    /// A claim id was appended twice.
    DuplicateClaim(ClaimId),
    /// A relation names a claim not present in history.
    UnknownClaim(ClaimId),
    /// A supersession crosses slots.
    CrossSlotSupersession,
    /// A transaction sequence is reused in one scope.
    DuplicateTx(u64),
    /// Valid time does not match the predicate mode.
    InvalidValidTime(ClaimId),
    /// Two histories are not consecutive pages of one read.
    PagesDoNotFollow,
}

impl fmt::Display for HistoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateClaim(id) => write!(f, "claim {id} is already in history"),
            Self::UnknownClaim(id) => write!(f, "claim {id} is not in history"),
            Self::CrossSlotSupersession => f.write_str("supersession cannot cross slots"),
            Self::DuplicateTx(seq) => write!(f, "transaction sequence {seq} is already used"),
            Self::InvalidValidTime(id) => write!(f, "claim {id} has invalid valid time"),
            Self::PagesDoNotFollow => f.write_str("the pages do not follow on in one read"),
        }
    }
}

impl core::error::Error for HistoryError {}

/// The part of one paged read a history holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PageSpan {
    /// Identity of the read: what was asked for, apart from the cursor.
    read: String,
    /// Transaction sequence the held records follow.
    after: u64,
    /// Cursor of the next page, when another may follow.
    next_after: Option<u64>,
}

/// Append-only history for one bounded read.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimHistory {
    claims: BTreeMap<ClaimId, ClaimRecord>,
    relations: Vec<HistoryRelation>,
    retractions: Vec<Retraction>,
    used_tx: BTreeMap<String, BTreeSet<u64>>,
    /// Present while records of the read are missing from this value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    partial: Option<PageSpan>,
}

impl ClaimHistory {
    /// Empty history.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            claims: BTreeMap::new(),
            relations: Vec::new(),
            retractions: Vec::new(),
            used_tx: BTreeMap::new(),
            partial: None,
        }
    }

    /// One page of a paged read: the records with a transaction sequence
    /// after `after`, up to `next_after` when another page may follow.
    ///
    /// A relation or retraction may name a claim on another page, so a page
    /// that is not the whole read is partial: [`project`](crate::project)
    /// refuses it until [`merge`](Self::merge) has added the rest. `read`
    /// names what was asked for, so that only pages of one read combine.
    ///
    /// # Errors
    ///
    /// [`HistoryError::PagesDoNotFollow`] when `next_after` is not past
    /// `after`: such pages would never add up to a read. A repeated claim or
    /// sequence, or, when the page is the whole read, a refusal of [`append_relation`](Self::append_relation) or
    /// [`append_retraction`](Self::append_retraction).
    pub fn page(
        read: String,
        after: u64,
        next_after: Option<u64>,
        claims: Vec<ClaimRecord>,
        relations: Vec<HistoryRelation>,
        retractions: Vec<Retraction>,
    ) -> Result<Self, HistoryError> {
        if next_after.is_some_and(|next| next <= after) {
            return Err(HistoryError::PagesDoNotFollow);
        }
        let mut history = Self::new();
        for record in claims {
            history.append_claim(record)?;
        }
        history.relations = relations;
        history.retractions = retractions;
        history.partial = Some(PageSpan {
            read,
            after,
            next_after,
        });
        history.completed()
    }

    /// Add the page that follows this one. After the last page the result is
    /// the history one page holding the whole read would give.
    ///
    /// # Errors
    ///
    /// [`HistoryError::PagesDoNotFollow`] unless `next` is the page this one
    /// names, of the same read. A repeated claim or sequence. On the last
    /// page, an endpoint still missing or a supersession across slots.
    pub fn merge(mut self, next: Self) -> Result<Self, HistoryError> {
        let (Some(mut span), Some(following)) = (self.partial.take(), next.partial) else {
            return Err(HistoryError::PagesDoNotFollow);
        };
        if span.next_after != Some(following.after) || span.read != following.read {
            return Err(HistoryError::PagesDoNotFollow);
        }
        for record in next.claims.into_values() {
            self.append_claim(record)?;
        }
        self.relations.extend(next.relations);
        self.retractions.extend(next.retractions);
        span.next_after = following.next_after;
        self.partial = Some(span);
        self.completed()
    }

    /// Whether no record of the read is missing. A history built by appends
    /// is complete.
    #[must_use]
    pub const fn is_complete(&self) -> bool {
        self.partial.is_none()
    }

    /// Once the pages cover the read, check what was deferred and drop the
    /// mark.
    fn completed(mut self) -> Result<Self, HistoryError> {
        let whole = self
            .partial
            .as_ref()
            .is_some_and(|span| span.after == 0 && span.next_after.is_none());
        if whole {
            for relation in &self.relations {
                self.check_relation(relation)?;
            }
            for retraction in &self.retractions {
                self.check_retraction(retraction)?;
            }
            self.partial = None;
        }
        Ok(self)
    }

    /// Append a claim without rewriting any earlier record.
    ///
    /// # Errors
    ///
    /// Duplicate claim id or transaction sequence within its scope.
    pub fn append_claim(&mut self, record: ClaimRecord) -> Result<(), HistoryError> {
        if self.claims.contains_key(&record.claim.id) {
            return Err(HistoryError::DuplicateClaim(record.claim.id));
        }
        let scope = record.claim.scope.to_string();
        if !self.used_tx.entry(scope).or_default().insert(record.tx.seq) {
            return Err(HistoryError::DuplicateTx(record.tx.seq));
        }
        self.claims.insert(record.claim.id, record);
        Ok(())
    }

    /// Append a relation, refusing cross-slot supersession.
    ///
    /// # Errors
    ///
    /// An unknown endpoint or a supersession across slots.
    pub fn append_relation(&mut self, relation: HistoryRelation) -> Result<(), HistoryError> {
        self.check_relation(&relation)?;
        self.relations.push(relation);
        Ok(())
    }

    fn check_relation(&self, relation: &HistoryRelation) -> Result<(), HistoryError> {
        let from = relation.relation.from();
        let Some(source) = self.claims.get(&from) else {
            return Err(HistoryError::UnknownClaim(from));
        };
        if let RelationTarget::Claim(target) = relation.relation.to() {
            let Some(target_record) = self.claims.get(&target) else {
                return Err(HistoryError::UnknownClaim(target));
            };
            if relation.relation.kind() == RelationKind::Supersedes
                && source.slot_id() != target_record.slot_id()
            {
                return Err(HistoryError::CrossSlotSupersession);
            }
        }
        Ok(())
    }

    /// Append a retraction without touching its target.
    ///
    /// # Errors
    ///
    /// The target is not in this history.
    pub fn append_retraction(&mut self, retraction: Retraction) -> Result<(), HistoryError> {
        self.check_retraction(&retraction)?;
        self.retractions.push(retraction);
        Ok(())
    }

    fn check_retraction(&self, retraction: &Retraction) -> Result<(), HistoryError> {
        if !self.claims.contains_key(&retraction.target) {
            return Err(HistoryError::UnknownClaim(retraction.target));
        }
        Ok(())
    }

    /// Claims by id.
    #[must_use]
    pub const fn claims(&self) -> &BTreeMap<ClaimId, ClaimRecord> {
        &self.claims
    }

    /// Appended relations.
    #[must_use]
    pub fn relations(&self) -> &[HistoryRelation] {
        &self.relations
    }

    /// Appended retractions.
    #[must_use]
    pub fn retractions(&self) -> &[Retraction] {
        &self.retractions
    }

    /// Highest transaction sequence present, or zero for empty history.
    #[must_use]
    pub fn high_water(&self) -> u64 {
        self.claims
            .values()
            .map(|record| record.tx.seq)
            .chain(self.relations.iter().map(|relation| relation.tx.seq))
            .chain(self.retractions.iter().map(|retraction| retraction.tx.seq))
            .max()
            .unwrap_or(0)
    }

    /// Whether all live records belong to the requested scope and subject.
    #[must_use]
    pub fn is_bounded_by(&self, scope: &Scope, subject: &SubjectRef) -> bool {
        self.claims
            .values()
            .all(|record| &record.claim.scope == scope && &record.claim.subject == subject)
    }
}
