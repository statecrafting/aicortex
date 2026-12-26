//! The review queue and the decisions that empty it (spec 023 B-1, B-3, B-4).
//!
//! An item names what is waiting by id: a quarantined memory, a contradiction
//! between two edges, a memory someone asked to have promoted, or a gate
//! override. It holds no content. The queue is filled by reconciliation
//! ([`ReviewQueue::collect`], D-4): the rows that need a person are the
//! quarantined memories and the open contradictions that already exist, so
//! reading them is the one way to find an item that cannot be missed, whether
//! the gate, the embedding worker, or the graph produced it.
//!
//! Every resolution stages its Decision into the durable outbox with its act
//! and the item close in one transaction. A rejection is the one act whose Decision is 014's: its
//! erasure and the item's close commit together and 014 hands the Decision to the outbox
//! from the receipt that transaction wrote (D-9). The Decision names ids and
//! reason codes. It never carries a body (constitution XIV).

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use aicortex_store::{
    Authority, Counters, DecisionOutbox, DecisionRefRepo, EMBEDDING_NAMESPACE, EmbeddingTarget,
    Eraser, Erasure, Lifecycle, MemoryRepo, ReasonCode, RefKind, ScopeId, embedding_processor,
    fingerprint, stage_active_embedding, stage_review_sources, validate_decision,
};
use aicortex_types::{AicortexTime, Memory, MemoryId, PromotionGrant, Scope, Status, TrustClass};
use rahi_ledger::{Decision, DecisionId, DecisionKind, Ledger, Outcome};
use rahi_store::{ProcessingKey, ReceiptKey, Statement, StoreHandle, TxnBuilder, Value, Work};
use rahi_types::{Error, Sub, UnixSeconds};
use serde::Deserialize;
use uuid::Uuid;

use crate::enrich::stated_end;
use crate::kinds::named_kind;
use crate::promotion::{Promoter, PromotionAsk};

/// Rows in a page when the caller names no limit.
pub const DEFAULT_PAGE_ROWS: u32 = 25;

/// The most rows one page returns, whatever the caller asks for.
pub const MAX_PAGE_ROWS: u32 = 100;

/// The longest reason text a resolution may carry, in characters.
///
/// The text reaches the ledger, so it is bounded and is a reviewer's words
/// about a choice, not a place to paste what was reviewed.
pub const MAX_REASON_CHARS: usize = 500;

/// The most items one reconciliation pass opens per source (D-4).
const MAX_COLLECT_ROWS: u32 = 200;

/// The most source memories one contradiction shows a reviewer.
const MAX_EVIDENCE_ROWS: u32 = 20;

/// What kind of decision an item waits for (B-1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ReviewKind {
    /// Content whose origin could not be established (013 B-7).
    Quarantine,
    /// Two active edges that disagree (017 B-10).
    Contradiction,
    /// A memory someone wants a client to act on (B-5).
    PromotionRequest,
    /// An operator's override of a gate refusal.
    GateOverride,
    /// Memories too alike to ignore and not alike enough to merge (034 B-3).
    NearDuplicate,
    /// A memory nothing has referenced in a long time (034 B-5).
    StaleMemory,
    /// A curation plan the retirement valve held (034 B-11, B-12).
    HeldRun,
    /// A memory whose own text states when it ends (034 B-4).
    StatedEnd,
    /// A memory whose own text names another kind (034 B-4).
    WrongKind,
}

impl ReviewKind {
    /// The discriminant the `kind` column stores.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Quarantine => "quarantine",
            Self::Contradiction => "contradiction",
            Self::PromotionRequest => "promotion_request",
            Self::GateOverride => "gate_override",
            Self::NearDuplicate => "near_duplicate",
            Self::StaleMemory => "stale_memory",
            Self::HeldRun => "held_run",
            Self::StatedEnd => "stated_end",
            Self::WrongKind => "wrong_kind",
        }
    }

    /// Every kind, in the order the vocabulary is written.
    pub const ALL: [Self; 9] = [
        Self::Quarantine,
        Self::Contradiction,
        Self::PromotionRequest,
        Self::GateOverride,
        Self::NearDuplicate,
        Self::StaleMemory,
        Self::HeldRun,
        Self::StatedEnd,
        Self::WrongKind,
    ];
}

impl fmt::Display for ReviewKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

impl FromStr for ReviewKind {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self, Error> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.label() == text)
            .ok_or_else(|| {
                Error::Validation(format!(
                    "review kind must be one of quarantine, contradiction, promotion_request, \
                     gate_override, near_duplicate, stale_memory, held_run, stated_end, \
                     wrong_kind; got {text:?}"
                ))
            })
    }
}

/// Where an item is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ReviewState {
    /// Waiting for a person.
    Open,
    /// A person decided, and a Decision records it.
    Resolved,
    /// What it waited on stopped needing a person without one deciding: the
    /// memory was erased, or the contradiction was closed elsewhere.
    Withdrawn,
}

impl ReviewState {
    /// The discriminant the `state` column stores.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Resolved => "resolved",
            Self::Withdrawn => "withdrawn",
        }
    }

    /// Every state.
    pub const ALL: [Self; 3] = [Self::Open, Self::Resolved, Self::Withdrawn];
}

impl fmt::Display for ReviewState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

impl FromStr for ReviewState {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self, Error> {
        Self::ALL
            .into_iter()
            .find(|state| state.label() == text)
            .ok_or_else(|| {
                Error::Validation(format!(
                    "review state must be one of open, resolved, withdrawn; got {text:?}"
                ))
            })
    }
}

/// One thing waiting for, or decided by, a person (B-1).
///
/// The scope is not a field: every read names it, so an item is always seen
/// through the scope that owns it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewItem {
    /// The item's id.
    pub id: String,
    /// What it waits for.
    pub kind: ReviewKind,
    /// The memory id, or the contradiction id, it is about.
    pub subject: String,
    /// When it was opened.
    pub created: UnixSeconds,
    /// Where it is.
    pub state: ReviewState,
    /// The subject that asked, for a promotion request a person made.
    pub requested_by: Option<Sub>,
    /// The subject that decided, once resolved.
    pub resolved_by: Option<Sub>,
    /// When it was decided.
    pub resolved_at: Option<UnixSeconds>,
    /// The resolution's label, once resolved.
    pub resolution: Option<String>,
    /// The reviewer's reason text, when the resolution took one.
    pub reason: Option<String>,
    /// The ledger Decision that records the resolution.
    pub decision_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ItemRow {
    item_id: String,
    kind: String,
    subject: String,
    created: i64,
    state: String,
    requested_by: Option<String>,
    resolved_by: Option<String>,
    resolved_at: Option<i64>,
    resolution: Option<String>,
    reason: Option<String>,
    decision_id: Option<String>,
}

const ITEM_COLUMNS: &str = "item_id, kind, subject, created, state, requested_by, resolved_by,
    resolved_at, resolution, reason, decision_id";

impl TryFrom<ItemRow> for ReviewItem {
    type Error = Error;

    fn try_from(row: ItemRow) -> Result<Self, Error> {
        let seconds = |value: i64, field: &str| {
            u64::try_from(value).map(UnixSeconds::new).map_err(|_| {
                Error::Integrity(format!(
                    "review item {} has a negative {field}",
                    row.item_id
                ))
            })
        };
        Ok(Self {
            kind: row.kind.parse().map_err(|_| {
                Error::Integrity(format!("review item {} has an unknown kind", row.item_id))
            })?,
            state: row.state.parse().map_err(|_| {
                Error::Integrity(format!("review item {} has an unknown state", row.item_id))
            })?,
            created: seconds(row.created, "created")?,
            resolved_at: row
                .resolved_at
                .map(|at| seconds(at, "resolved_at"))
                .transpose()?,
            requested_by: row.requested_by.map(Sub::new),
            resolved_by: row.resolved_by.map(Sub::new),
            id: row.item_id,
            subject: row.subject,
            resolution: row.resolution,
            reason: row.reason,
            decision_id: row.decision_id,
        })
    }
}

/// Which items a listing returns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReviewFilter {
    /// Only this kind, when set.
    pub kind: Option<ReviewKind>,
    /// Only this state, when set.
    pub state: Option<ReviewState>,
}

/// One keyset page of the queue, oldest first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewPage {
    /// The items.
    pub items: Vec<ReviewItem>,
    /// The cursor of the next page, absent on the last one.
    pub next: Option<String>,
}

/// What one reconciliation pass did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Collected {
    /// Items opened for quarantined memories and open contradictions.
    pub opened: u64,
    /// Open items whose subject no longer needs a person.
    pub withdrawn: u64,
}

/// The two edges of a contradiction, by id (017 B-10).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContradictionPair {
    /// The lesser edge id.
    pub edge_a: String,
    /// The greater edge id.
    pub edge_b: String,
    /// The shared subject entity.
    pub subject: String,
    /// The shared predicate, from the closed vocabulary (017 D-1).
    pub predicate: String,
}

/// A decision a person takes on one item (B-3, B-4, B-5).
///
/// One variant per choice, so a resolution that does not fit the item's kind
/// is a refusal and not a guess.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolution {
    /// Quarantine: let the memory in, at `Assertion` and never higher
    /// (FR-001).
    Admit,
    /// Quarantine: erase the memory through 014 B-7.
    Reject,
    /// Contradiction: keep `survivor`, and supersede the other edge.
    KeepEdge {
        /// The edge that stays active.
        survivor: String,
        /// Why, in the reviewer's words (B-4).
        reason: String,
    },
    /// Contradiction: both edges were true, each in its own period; the
    /// earlier one ends at `boundary` and the later one begins there.
    Disjoint {
        /// The second the periods meet.
        boundary: UnixSeconds,
        /// Why, in the reviewer's words (B-4).
        reason: String,
    },
    /// Promotion request: promote the memory (B-5).
    Approve {
        /// How long before the promotion is reviewed again; the default
        /// applies when absent (D-1 of this spec).
        interval_secs: Option<u64>,
    },
    /// Promotion request: refuse, and leave the memory as it is.
    Decline,
    /// Gate override: note it and close the item.
    Acknowledge,
    /// Stale memory: it still holds; leave it, and do not ask again for
    /// another period (034 D-22).
    Keep,
    /// Stale memory: it no longer holds; expire it (034 D-22).
    Expire,
    /// Near-duplicate: both say the same; the earlier one stays (034 D-26).
    Merge,
    /// Near-duplicate: they say different things; keep both, and do not ask
    /// about this pair again (034 D-26).
    Distinct,
    /// Stated end: the memory ends after the day its text states (034 D-37).
    SetEnd,
    /// Stated end: it does not; leave it, and do not ask again (034 D-37).
    NoEnd,
    /// Wrong kind: the memory is of the kind its text names (034 D-43).
    SetKind,
    /// Wrong kind: it is not; leave it, and do not ask again (034 D-43).
    KeepKind,
}

impl Resolution {
    /// The kind of item this resolution answers.
    #[must_use]
    pub const fn kind(&self) -> ReviewKind {
        match self {
            Self::Admit | Self::Reject => ReviewKind::Quarantine,
            Self::KeepEdge { .. } | Self::Disjoint { .. } => ReviewKind::Contradiction,
            Self::Approve { .. } | Self::Decline => ReviewKind::PromotionRequest,
            Self::Acknowledge => ReviewKind::GateOverride,
            Self::Keep | Self::Expire => ReviewKind::StaleMemory,
            Self::Merge | Self::Distinct => ReviewKind::NearDuplicate,
            Self::SetEnd | Self::NoEnd => ReviewKind::StatedEnd,
            Self::SetKind | Self::KeepKind => ReviewKind::WrongKind,
        }
    }

    /// The label stored on the item and named in the Decision.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Admit => "admit",
            Self::Reject => "reject",
            Self::KeepEdge { .. } => "keep_edge",
            Self::Disjoint { .. } => "disjoint",
            Self::Approve { .. } => "approve",
            Self::Decline => "decline",
            Self::Acknowledge => "acknowledge",
            Self::Keep => "keep",
            Self::Expire => "expire",
            Self::Merge => "merge",
            Self::Distinct => "distinct",
            Self::SetEnd => "set_end",
            Self::NoEnd => "no_end",
            Self::SetKind => "set_kind",
            Self::KeepKind => "keep_kind",
        }
    }

    /// The closed reason code the resolution's Decision carries (024 B-2).
    #[must_use]
    pub const fn reason_code(&self) -> ReasonCode {
        match self {
            Self::Admit => ReasonCode::ReviewAdmit,
            Self::Reject => ReasonCode::ReviewReject,
            Self::KeepEdge { .. } | Self::Disjoint { .. } => ReasonCode::ReviewContradiction,
            Self::Approve { .. } => ReasonCode::Promotion,
            Self::Decline => ReasonCode::ReviewDecline,
            Self::Acknowledge => ReasonCode::ReviewAcknowledge,
            Self::Keep | Self::Expire => ReasonCode::ReviewStale,
            Self::Merge | Self::Distinct => ReasonCode::ReviewDuplicate,
            Self::SetEnd | Self::NoEnd => ReasonCode::ReviewEnd,
            Self::SetKind | Self::KeepKind => ReasonCode::ReviewKind,
        }
    }

    fn reason(&self) -> Option<&str> {
        match self {
            Self::KeepEdge { reason, .. } | Self::Disjoint { reason, .. } => Some(reason),
            Self::Admit
            | Self::Reject
            | Self::Approve { .. }
            | Self::Decline
            | Self::Acknowledge
            | Self::Keep
            | Self::Expire
            | Self::Merge
            | Self::Distinct
            | Self::SetEnd
            | Self::NoEnd
            | Self::SetKind
            | Self::KeepKind => None,
        }
    }
}

/// The queue: opening items, reading them, and counting what waits.
#[derive(Clone, Copy, Debug, Default)]
pub struct ReviewQueue;

impl ReviewQueue {
    /// Stage the acknowledgement item with its admission (068 B-7).
    ///
    /// # Errors
    /// A timestamp outside the store's integer range.
    pub fn stage_gate_override(
        txn: &mut TxnBuilder,
        scope: &Scope,
        memory: MemoryId,
        by: &Sub,
        now: UnixSeconds,
    ) -> Result<String, Error> {
        let id = format!("rvw-{}", Uuid::now_v7().simple());
        txn.push(Statement::with_params(
            "INSERT INTO review_item (item_id, scope_id, kind, subject, created, state, requested_by)
             VALUES (?1, ?2, 'gate_override', ?3, ?4, 'open', ?5)",
            vec![Value::from(id.as_str()), Value::from(&ScopeId::of(scope)),
                 Value::from(memory.to_string()), Value::Integer(sql_seconds(now)?),
                 Value::from(by.as_str())],
        ));
        Ok(id)
    }

    /// The queue.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Reconcile the queue with the scope (D-4).
    ///
    /// Opens an item for each quarantined memory and each open contradiction
    /// that has none, and withdraws an open item whose subject no longer
    /// needs a person. The two halves are idempotent: the partial unique index
    /// on open items makes a second pass insert nothing, so any number of
    /// readers can reconcile at once. A pass touches at most 200 new rows per
    /// source and says nothing is wrong with the rest: the next pass takes
    /// them.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn collect(
        &self,
        store: &StoreHandle,
        scope: &Scope,
        now: UnixSeconds,
    ) -> Result<Collected, Error> {
        let scope_id = ScopeId::of(scope);
        let at = sql_seconds(now)?;
        let mut txn = TxnBuilder::new();

        let quarantined: Vec<SubjectRow> = store
            .query_consistent(
                "SELECT m.id AS subject FROM memory m
                 WHERE m.scope_id = ?1 AND m.status = 'quarantined'
                   AND NOT EXISTS (
                     SELECT 1 FROM review_item r
                     WHERE r.scope_id = ?1 AND r.kind = 'quarantine'
                       AND r.subject = m.id AND r.state = 'open')
                 ORDER BY m.created, m.id LIMIT ?2",
                vec![
                    Value::from(&scope_id),
                    Value::Integer(i64::from(MAX_COLLECT_ROWS)),
                ],
            )
            .await?;
        let contradictions: Vec<SubjectRow> = store
            .query_consistent(
                "SELECT c.contradiction_id AS subject FROM contradiction c
                 WHERE c.scope_id = ?1 AND c.status = 'open'
                   AND NOT EXISTS (
                     SELECT 1 FROM review_item r
                     WHERE r.scope_id = ?1 AND r.kind = 'contradiction'
                       AND r.subject = c.contradiction_id AND r.state = 'open')
                 ORDER BY c.detected, c.contradiction_id LIMIT ?2",
                vec![
                    Value::from(&scope_id),
                    Value::Integer(i64::from(MAX_COLLECT_ROWS)),
                ],
            )
            .await?;
        let opened = u64::try_from(quarantined.len() + contradictions.len()).unwrap_or(u64::MAX);
        for (kind, rows) in [
            (ReviewKind::Quarantine, quarantined),
            (ReviewKind::Contradiction, contradictions),
        ] {
            for row in rows {
                txn.push(open_statement(&scope_id, kind, &row.subject, None, at));
            }
        }

        for sql in WITHDRAW_SQL {
            txn.push(Statement::with_params(
                sql,
                vec![Value::from(&scope_id), Value::Integer(at)],
            ));
        }
        let statements = txn.into_statements();
        let withdraw_from = statements.len().saturating_sub(WITHDRAW_SQL.len());
        let results = store.txn(statements).await?;
        let withdrawn = results
            .iter()
            .skip(withdraw_from)
            .fold(0_u64, |total, result| {
                total.saturating_add(result.rows_affected)
            });
        Ok(Collected { opened, withdrawn })
    }

    /// One keyset page of the scope's items, oldest first, at most
    /// [`MAX_PAGE_ROWS`].
    ///
    /// `after` is a cursor this function returned. It only positions a read
    /// inside a scope the caller already owns, so it is not signed (as 017
    /// D-9's entity cursor is not).
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] for a limit of zero or a cursor that is not one
    /// this function returned; the store's error.
    pub async fn list(
        &self,
        store: &StoreHandle,
        scope: &Scope,
        filter: ReviewFilter,
        limit: Option<u32>,
        after: Option<&str>,
    ) -> Result<ReviewPage, Error> {
        let limit = limit.unwrap_or(DEFAULT_PAGE_ROWS);
        if limit == 0 {
            return Err(Error::Validation(
                "a review page must ask for at least one row".to_owned(),
            ));
        }
        let limit = limit.min(MAX_PAGE_ROWS);
        let (after_created, after_id) = match after {
            None => (None, None),
            Some(cursor) => {
                let (created, id) = parse_cursor(cursor)?;
                (Some(created), Some(id))
            }
        };
        let rows: Vec<ItemRow> = store
            .query_consistent(
                format!(
                    "SELECT {ITEM_COLUMNS} FROM review_item
                     WHERE scope_id = ?1
                       AND (?2 IS NULL OR kind = ?2)
                       AND (?3 IS NULL OR state = ?3)
                       AND (?4 IS NULL OR created > ?4 OR (created = ?4 AND item_id > ?5))
                     ORDER BY created, item_id LIMIT ?6"
                ),
                vec![
                    Value::from(&ScopeId::of(scope)),
                    Value::from(filter.kind.map(|kind| kind.label().to_owned())),
                    Value::from(filter.state.map(|state| state.label().to_owned())),
                    Value::from(after_created),
                    Value::from(after_id),
                    // One extra row says whether another page follows.
                    Value::Integer(i64::from(limit) + 1),
                ],
            )
            .await?;
        let mut items = rows
            .into_iter()
            .map(ReviewItem::try_from)
            .collect::<Result<Vec<_>, _>>()?;
        let next = if items.len() > usize::try_from(limit).unwrap_or(usize::MAX) {
            items.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
            items
                .last()
                .map(|last| format!("{}.{}", last.created.get(), last.id))
        } else {
            None
        };
        Ok(ReviewPage { items, next })
    }

    /// The item `id` in `scope`, or `None`.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn get(
        &self,
        store: &StoreHandle,
        scope: &Scope,
        id: &str,
    ) -> Result<Option<ReviewItem>, Error> {
        item_in(store, &ScopeId::of(scope), id).await
    }

    /// How many items of `kind` (any when `None`) wait for a person.
    ///
    /// It counts what is stored. Call [`Self::collect`] first when the answer
    /// must include a memory quarantined a moment ago.
    ///
    /// # Errors
    ///
    /// The store's error, or [`Error::Integrity`] for a negative count.
    pub async fn open_count(
        &self,
        store: &StoreHandle,
        scope: &Scope,
        kind: Option<ReviewKind>,
    ) -> Result<u64, Error> {
        let rows: Vec<CountRow> = store
            .query_consistent(
                "SELECT COUNT(*) AS count FROM review_item
                 WHERE scope_id = ?1 AND state = 'open' AND (?2 IS NULL OR kind = ?2)",
                vec![
                    Value::from(&ScopeId::of(scope)),
                    Value::from(kind.map(|kind| kind.label().to_owned())),
                ],
            )
            .await?;
        count_of(rows)
    }

    /// Ask for a promotion (B-1): open a `PromotionRequest` for `memory`.
    ///
    /// Anyone with write access to the scope may ask, an agent included,
    /// because asking decides nothing; only [`Reviewer::resolve`] by an
    /// interactive principal promotes (B-8). A second request while one is
    /// open returns the open one.
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`] when the memory is not in the scope;
    /// [`Error::Conflict`] when it is not active, is already instruction
    /// grade or is a correction no person made (014 B-4), or changed while the
    /// request was opened; the store's error.
    pub async fn request_promotion(
        &self,
        store: &StoreHandle,
        scope: &Scope,
        memory: MemoryId,
        requested_by: &Sub,
        now: UnixSeconds,
    ) -> Result<ReviewItem, Error> {
        let found = MemoryRepo::new()
            .get(store, scope, memory)
            .await?
            .ok_or_else(|| Error::NotFound(format!("memory {memory} is not in this scope")))?;
        if found.status != Status::Active {
            return Err(Error::Conflict(format!(
                "memory {memory} is {} and only an active memory can be put forward for promotion",
                found.status.label()
            )));
        }
        if found.trust.is_actionable() {
            return Err(Error::Conflict(format!(
                "memory {memory} is already instruction grade"
            )));
        }
        crate::promotion::refuse_unpromotable(store, &found).await?;
        let scope_id = ScopeId::of(scope);
        let statement = open_statement(
            &scope_id,
            ReviewKind::PromotionRequest,
            &memory.to_string(),
            Some(requested_by),
            sql_seconds(now)?,
        );
        store.txn(vec![statement]).await?;
        let rows: Vec<ItemRow> = store
            .query_consistent(
                format!(
                    "SELECT {ITEM_COLUMNS} FROM review_item
                     WHERE scope_id = ?1 AND kind = 'promotion_request'
                       AND subject = ?2 AND state = 'open'"
                ),
                vec![Value::from(&scope_id), Value::from(memory.to_string())],
            )
            .await?;
        rows.into_iter()
            .next()
            .map(ReviewItem::try_from)
            .transpose()?
            .ok_or_else(|| {
                // A concurrent collection withdrew it between the two reads:
                // the memory changed state, so asking again decides afresh.
                Error::Conflict(format!(
                    "the promotion request for {memory} was withdrawn while being opened; \
                     the memory is no longer an active assertion"
                ))
            })
    }

    /// The memories a reviewer needs to see to decide `item`, at most 20.
    ///
    /// A quarantine or a promotion request is about one memory. A
    /// contradiction is decided on the memories its two edges were read from.
    /// A gate override names none until its producer is specified (D-4).
    /// Ids only: the routes put the bodies inside 019's envelope.
    ///
    /// # Errors
    ///
    /// [`Error::Integrity`] when the subject is not an id of its kind; the
    /// store's error.
    pub async fn evidence(
        &self,
        store: &StoreHandle,
        scope: &Scope,
        item: &ReviewItem,
    ) -> Result<Vec<MemoryId>, Error> {
        match item.kind {
            // No producer opens a gate override yet, and its subject is not
            // specified (D-4), so it names no memory to show.
            ReviewKind::GateOverride => Ok(Vec::new()),
            // A held plan is a set of counts (034 D-15).
            ReviewKind::HeldRun => Ok(Vec::new()),
            ReviewKind::NearDuplicate => pair_of(&item.subject).map(|(a, b)| vec![a, b]),
            ReviewKind::Quarantine
            | ReviewKind::PromotionRequest
            | ReviewKind::StaleMemory
            | ReviewKind::StatedEnd
            | ReviewKind::WrongKind => {
                let id = MemoryId::parse(&item.subject).map_err(|_| {
                    Error::Integrity(format!("review item {} names no memory", item.id))
                })?;
                Ok(vec![id])
            }
            ReviewKind::Contradiction => {
                let rows: Vec<SubjectRow> = store
                    .query_consistent(
                        "SELECT DISTINCT s.memory_id AS subject FROM contradiction c
                         JOIN edge_source s ON s.scope_id = c.scope_id
                          AND (s.edge_id = c.edge_a OR s.edge_id = c.edge_b)
                         WHERE c.scope_id = ?1 AND c.contradiction_id = ?2
                         ORDER BY s.memory_id LIMIT ?3",
                        vec![
                            Value::from(&ScopeId::of(scope)),
                            Value::from(item.subject.as_str()),
                            Value::Integer(i64::from(MAX_EVIDENCE_ROWS)),
                        ],
                    )
                    .await?;
                rows.into_iter()
                    .map(|row| {
                        MemoryId::parse(&row.subject).map_err(|_| {
                            Error::Integrity("an edge source is not a memory id".to_owned())
                        })
                    })
                    .collect()
            }
        }
    }

    /// When each of `ids` stops being true; one that names no end is left out.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn ends(
        &self,
        store: &StoreHandle,
        scope: &Scope,
        ids: &[MemoryId],
    ) -> Result<BTreeMap<String, i64>, Error> {
        let ids: Vec<String> = ids.iter().map(ToString::to_string).collect();
        let rows: Vec<EndRow> = store
            .query_consistent(
                "SELECT id, valid_until FROM memory
                 WHERE scope_id = ?1 AND valid_until IS NOT NULL
                   AND id IN (SELECT value FROM json_each(?2))",
                vec![
                    Value::from(&ScopeId::of(scope)),
                    Value::from(serde_json::json!(ids).to_string()),
                ],
            )
            .await?;
        Ok(rows
            .into_iter()
            .map(|row| (row.id, row.valid_until))
            .collect())
    }

    /// The two edges of the contradiction `id`, or `None`.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn contradiction(
        &self,
        store: &StoreHandle,
        scope: &Scope,
        id: &str,
    ) -> Result<Option<ContradictionPair>, Error> {
        contradiction_in(store, &ScopeId::of(scope), id)
            .await
            .map(|found| found.map(|(pair, _)| pair))
    }
}

/// Applies the decisions that empty the queue (B-3, B-4, B-5).
#[derive(Clone, Copy)]
pub struct Reviewer<'a> {
    store: &'a StoreHandle,
    ledger: &'a Ledger,
    grant: &'a PromotionGrant,
}

impl<'a> Reviewer<'a> {
    /// The reviewer, over the store it decides in and the ledger it records in.
    /// To approve a promotion request is to promote, which takes the grant.
    #[must_use]
    pub const fn new(
        store: &'a StoreHandle,
        ledger: &'a Ledger,
        grant: &'a PromotionGrant,
    ) -> Self {
        Self {
            store,
            ledger,
            grant,
        }
    }

    /// Resolve the open item `id` of `scope` as `by`.
    ///
    /// The caller has already established that `by` is an interactive
    /// principal with the review authority (B-8); this function takes the
    /// subject and never a token, so it cannot be handed an automated
    /// client's credential by mistake. The Decision and act commit together
    /// with the item close. A failed act rolls back its Decision too.
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`] for an item that is not in the scope;
    /// [`Error::Conflict`] when it is not open, its subject has moved on, or
    /// the act lost a race; [`Error::Validation`] when the resolution does
    /// not answer the item's kind or a reason is missing or too long; the
    /// store's or the ledger's error.
    pub async fn resolve(
        &self,
        scope: &Scope,
        id: &str,
        by: &Sub,
        resolution: &Resolution,
        now: UnixSeconds,
    ) -> Result<ReviewItem, Error> {
        let scope_id = ScopeId::of(scope);
        let item = item_in(self.store, &scope_id, id)
            .await?
            .ok_or_else(|| Error::NotFound(format!("review item {id} is not in this scope")))?;
        if item.state != ReviewState::Open {
            return Err(Error::Conflict(format!(
                "review item {id} is {} and only an open item can be resolved",
                item.state
            )));
        }
        if resolution.kind() != item.kind {
            return Err(Error::Validation(format!(
                "resolution {} answers a {} item, and item {id} is a {} item",
                resolution.label(),
                resolution.kind(),
                item.kind
            )));
        }
        validate_reason(resolution)?;

        let closing = Closing {
            scope_id: &scope_id,
            item_id: &item.id,
            by,
            now,
            resolution: resolution.label(),
            reason: resolution.reason(),
        };
        match resolution {
            Resolution::Admit => self.admit(scope, &item, &closing).await?,
            Resolution::Reject => self.reject(scope, &item, &closing).await?,
            Resolution::KeepEdge { survivor, .. } => {
                self.keep_edge(scope, &item, &closing, survivor).await?;
            }
            Resolution::Disjoint { boundary, .. } => {
                self.disjoint(scope, &item, &closing, *boundary).await?;
            }
            Resolution::Approve { interval_secs } => {
                let memory = MemoryId::parse(&item.subject)
                    .map_err(|_| Error::Integrity(format!("review item {id} names no memory")))?;
                let ask = PromotionAsk {
                    scope,
                    memory,
                    by,
                    interval_secs: *interval_secs,
                    now,
                };
                // Promotion closes this item, with the others open for the
                // memory, in its own transaction (B-5).
                Promoter::new(self.store, self.ledger)
                    .promote_for_item(self.grant, ask, id)
                    .await?;
            }
            Resolution::Decline => {
                let decision = decide(
                    "review.decline",
                    &item,
                    scope,
                    by,
                    "a promotion request was declined",
                    resolution,
                )?;
                close_only(
                    self.store,
                    scope,
                    &item,
                    &closing,
                    &decision,
                    RefKind::ReviewDecline,
                )
                .await?;
            }
            Resolution::Acknowledge => {
                let decision = decide(
                    "review.acknowledge",
                    &item,
                    scope,
                    by,
                    "a gate override was acknowledged",
                    resolution,
                )?;
                close_only(
                    self.store,
                    scope,
                    &item,
                    &closing,
                    &decision,
                    RefKind::ReviewAcknowledge,
                )
                .await?;
            }
            Resolution::Keep | Resolution::Expire => {
                self.stale(scope, &item, &closing, resolution).await?;
            }
            Resolution::Merge | Resolution::Distinct => {
                self.pair(scope, &item, &closing, resolution).await?;
            }
            Resolution::SetEnd | Resolution::NoEnd => {
                self.stated(scope, &item, &closing, resolution).await?;
            }
            Resolution::SetKind | Resolution::KeepKind => {
                self.named(scope, &item, &closing, resolution).await?;
            }
        }
        item_in(self.store, &scope_id, id).await?.ok_or_else(|| {
            Error::Integrity(format!("review item {id} disappeared while being resolved"))
        })
    }

    /// Stale memory, keep or expire: a person's act on the memory they were
    /// shown, so no run and no valve (034 D-22).
    async fn stale(
        &self,
        scope: &Scope,
        item: &ReviewItem,
        closing: &Closing<'_>,
        resolution: &Resolution,
    ) -> Result<(), Error> {
        let id = subject_memory(item)?;
        let Some((mut memory, record)) = load(self.store, scope, id).await? else {
            return Err(Error::NotFound(format!("memory {id} is not in this scope")));
        };
        if memory.status != Status::Active || memory.updated >= item.created {
            return Err(Error::Conflict(format!(
                "memory {id} is no longer as it was when it was put up for review"
            )));
        }
        let expire = *resolution == Resolution::Expire;
        let reason = if expire {
            "a stale memory was expired"
        } else {
            "a stale memory was kept"
        };
        let decision = decide("review.stale", item, scope, closing.by, reason, resolution)?;
        let mut txn = TxnBuilder::new();
        txn.push(DecisionOutbox::stage(scope, &decision, closing.now)?);
        txn.push(as_shown(closing.scope_id, id, item.created)?);
        if expire {
            let active = memory.status;
            memory.status = Status::Expired;
            memory.updated = closing.now;
            txn.push(memory_update(
                closing.scope_id,
                &memory,
                active.label(),
                &record,
            )?);
            Counters::adjust(&mut txn, closing.scope_id, memory.kind, &active, -1);
            Counters::adjust(&mut txn, closing.scope_id, memory.kind, &memory.status, 1);
        }
        DecisionRefRepo::stage(
            &mut txn,
            scope,
            id,
            decision.id.as_str(),
            RefKind::Curate,
            closing.now,
        );
        txn.push(closing.statement(decision.id.as_str())?);
        self.store.txn(txn.into_statements()).await?;
        Ok(())
    }

    /// Stated end, set or not: a person's act on the memory they were shown, so
    /// no run and no valve (034 D-37). The date is read from the text again,
    /// which has not changed since they were asked.
    async fn stated(
        &self,
        scope: &Scope,
        item: &ReviewItem,
        closing: &Closing<'_>,
        resolution: &Resolution,
    ) -> Result<(), Error> {
        let id = subject_memory(item)?;
        let (memory, _) = self.as_asked(scope, item, id).await?;
        let set = *resolution == Resolution::SetEnd;
        let reason = if set {
            "a memory was given the end its text states"
        } else {
            "a memory was left without the end its text states"
        };
        let decision = decide("review.end", item, scope, closing.by, reason, resolution)?;
        let mut txn = TxnBuilder::new();
        txn.push(DecisionOutbox::stage(scope, &decision, closing.now)?);
        txn.push(as_shown(closing.scope_id, id, item.created)?);
        if set {
            let end = stated_end(&memory.body.text)
                .ok_or_else(|| Error::Conflict(format!("the text of memory {id} states no end")))?;
            // A NULL status is refused: it got an end since the person was asked.
            txn.push(Statement::with_params(
                "UPDATE memory SET status = CASE WHEN valid_until IS NULL THEN status END
                 WHERE scope_id = ?1 AND id = ?2",
                vec![Value::from(closing.scope_id), Value::from(id.to_string())],
            ));
            Lifecycle::set_valid_until(&mut txn, scope, id, Some(end));
        }
        DecisionRefRepo::stage(
            &mut txn,
            scope,
            id,
            decision.id.as_str(),
            RefKind::Curate,
            closing.now,
        );
        txn.push(closing.statement(decision.id.as_str())?);
        self.store.txn(txn.into_statements()).await?;
        Ok(())
    }

    /// Wrong kind, changed or kept: a person's act on the memory they were
    /// shown, so no run and no valve (034 D-43). The kind is read from the text
    /// again, which has not changed since they were asked.
    async fn named(
        &self,
        scope: &Scope,
        item: &ReviewItem,
        closing: &Closing<'_>,
        resolution: &Resolution,
    ) -> Result<(), Error> {
        let id = subject_memory(item)?;
        let (mut memory, record) = self.as_asked(scope, item, id).await?;
        let set = *resolution == Resolution::SetKind;
        let reason = if set {
            "a memory was given the kind its text names"
        } else {
            "a memory kept a kind other than its text names"
        };
        let mut decision = decide("review.kind", item, scope, closing.by, reason, resolution)?;
        let mut change = TxnBuilder::new();
        if set {
            let prior = memory.kind;
            memory.kind = named_kind(&memory.body.text)
                .filter(|kind| *kind != prior)
                .ok_or_else(|| {
                    Error::Conflict(format!("the text of memory {id} names no other kind"))
                })?;
            // The kind is part of the fingerprint (014 B-1), so the store would
            // refuse this one. Whoever is asked can keep the kind, or erase one.
            let digest = fingerprint::of_memory(&memory);
            let holder = MemoryRepo::new()
                .fingerprint_holder(self.store, scope, &digest)
                .await?;
            if let Some(holder) = holder {
                return Err(Error::Conflict(format!(
                    "memory {holder} says the same and is a {} already",
                    memory.kind.label()
                )));
            }
            let mut payload = decision.payload.as_value().clone();
            if let Some(payload) = payload.as_object_mut() {
                payload.insert("prior_kind".to_owned(), prior.label().into());
                payload.insert("new_kind".to_owned(), memory.kind.label().into());
            }
            decision = decision.with_payload(payload);
            validate_decision(&decision)?;
            memory.updated = closing.now;
            change.push(memory_update(
                closing.scope_id,
                &memory,
                Status::Active.label(),
                &record,
            )?);
            change.push(Statement::with_params(
                "UPDATE memory SET kind = ?3, fingerprint = ?4, fingerprint_version = 1
                 WHERE scope_id = ?1 AND id = ?2",
                vec![
                    Value::from(closing.scope_id),
                    Value::from(id.to_string()),
                    Value::from(memory.kind.label()),
                    Value::from(digest),
                ],
            ));
            Counters::adjust(&mut change, closing.scope_id, prior, &memory.status, -1);
            Counters::adjust(
                &mut change,
                closing.scope_id,
                memory.kind,
                &memory.status,
                1,
            );
        }
        let mut txn = TxnBuilder::new();
        txn.push(DecisionOutbox::stage(scope, &decision, closing.now)?);
        txn.push(as_shown(closing.scope_id, id, item.created)?);
        for statement in change.into_statements() {
            txn.push(statement);
        }
        DecisionRefRepo::stage(
            &mut txn,
            scope,
            id,
            decision.id.as_str(),
            RefKind::Curate,
            closing.now,
        );
        txn.push(closing.statement(decision.id.as_str())?);
        self.store.txn(txn.into_statements()).await?;
        Ok(())
    }

    /// Near-duplicate, merge or keep both: a person's act on one pair, so no
    /// run and no valve (034 D-26).
    async fn pair(
        &self,
        scope: &Scope,
        item: &ReviewItem,
        closing: &Closing<'_>,
        resolution: &Resolution,
    ) -> Result<(), Error> {
        let (earlier, later) = pair_of(&item.subject)?;
        let (first, _) = self.as_asked(scope, item, earlier).await?;
        let (second, record) = self.as_asked(scope, item, later).await?;
        let merge = *resolution == Resolution::Merge;
        if merge {
            self.may_merge(closing.scope_id, &first, &second).await?;
        }
        let reason = if merge {
            "two near-duplicates were merged"
        } else {
            "two similar memories were kept apart"
        };
        let decision = decide(
            "review.duplicate",
            item,
            scope,
            closing.by,
            reason,
            resolution,
        )?;
        let mut txn = TxnBuilder::new();
        txn.push(DecisionOutbox::stage(scope, &decision, closing.now)?);
        for id in [earlier, later] {
            txn.push(as_shown(closing.scope_id, id, item.created)?);
        }
        if merge {
            txn.push(Statement::with_params(
                format!(
                    "UPDATE memory SET status = CASE WHEN {CONTRADICTED} OR {REQUESTED} THEN NULL
                         ELSE status END
                     WHERE scope_id = ?1 AND id = ?3"
                ),
                pair_params(closing.scope_id, earlier, later),
            ));
            stage_supersede(&mut txn, scope, second, &record, earlier, closing.now)?;
        }
        for id in [earlier, later] {
            DecisionRefRepo::stage(
                &mut txn,
                scope,
                id,
                decision.id.as_str(),
                RefKind::Curate,
                closing.now,
            );
        }
        txn.push(closing.statement(decision.id.as_str())?);
        self.store.txn(txn.into_statements()).await?;
        Ok(())
    }

    /// A memory `item` is about, unless it changed since a person was asked.
    async fn as_asked(
        &self,
        scope: &Scope,
        item: &ReviewItem,
        id: MemoryId,
    ) -> Result<(Memory, String), Error> {
        load(self.store, scope, id)
            .await?
            .filter(|(memory, _)| memory.status == Status::Active && memory.updated < item.created)
            .ok_or_else(|| {
                Error::Conflict(format!(
                    "memory {id} is no longer as it was when it was put up for review"
                ))
            })
    }

    /// Refuse a merge that would decide more than whether two memories say the
    /// same (034 D-26).
    async fn may_merge(
        &self,
        scope_id: &ScopeId,
        earlier: &Memory,
        later: &Memory,
    ) -> Result<(), Error> {
        let open: Vec<OpenRow> = self
            .store
            .query_consistent(
                format!("SELECT {CONTRADICTED} AS contradicted, {REQUESTED} AS requested"),
                pair_params(scope_id, earlier.id, later.id),
            )
            .await?;
        let is_open = |of: fn(&OpenRow) -> i64| open.iter().any(|row| of(row) != 0);
        let why = if matches!(later.trust, TrustClass::Instruction { .. }) {
            "the later one is an instruction; demote it first"
        } else if earlier.kind != later.kind {
            "they are of different kinds"
        } else if is_open(|row| row.contradicted) {
            "one of them has an open contradiction; resolve it first"
        } else if is_open(|row| row.requested) {
            "a promotion of the later one is waiting for an answer; give it first"
        } else {
            return Ok(());
        };
        Err(Error::Conflict(format!(
            "memories {} and {} cannot be merged: {why}",
            earlier.id, later.id
        )))
    }

    /// Quarantine, admit (B-3, FR-001).
    async fn admit(
        &self,
        scope: &Scope,
        item: &ReviewItem,
        closing: &Closing<'_>,
    ) -> Result<(), Error> {
        let id = subject_memory(item)?;
        let (mut memory, expected) = load(self.store, scope, id)
            .await?
            .ok_or_else(|| Error::NotFound(format!("memory {id} is not in this scope")))?;
        if memory.status != Status::Quarantined {
            return Err(Error::Conflict(format!(
                "memory {id} is {} and only a quarantined memory can be admitted",
                memory.status.label()
            )));
        }
        memory.status = Status::Active;
        // Never higher than an assertion: an admitted memory has an origin
        // nobody could establish, so it is somebody's claim (FR-001).
        memory.trust = TrustClass::Assertion;
        memory.updated = closing.now;
        let target = EmbeddingTarget::observe(self.store).await?;

        let decision = decide(
            "review.admit",
            item,
            scope,
            closing.by,
            "a quarantined memory was admitted at assertion grade",
            &Resolution::Admit,
        )?;
        let mut txn = TxnBuilder::new();
        txn.push(DecisionOutbox::stage(scope, &decision, closing.now)?);
        txn.push(memory_update(
            closing.scope_id,
            &memory,
            Status::Quarantined.label(),
            &expected,
        )?);
        Counters::adjust(
            &mut txn,
            closing.scope_id,
            memory.kind,
            &Status::Quarantined,
            -1,
        );
        Counters::adjust(&mut txn, closing.scope_id, memory.kind, &Status::Active, 1);
        // The embedding worker holds a quarantined memory's work as a dead
        // letter; admission puts it back (015 B-1).
        stage_embedding(&mut txn, closing.scope_id, id, &target, closing.now)?;
        DecisionRefRepo::stage(
            &mut txn,
            scope,
            id,
            decision.id.as_str(),
            RefKind::ReviewAdmit,
            closing.now,
        );
        txn.push(closing.statement(decision.id.as_str())?);
        self.store.txn(txn.into_statements()).await?;
        Ok(())
    }

    /// Quarantine, reject: erasure, through 014 B-7 (B-3).
    async fn reject(
        &self,
        scope: &Scope,
        item: &ReviewItem,
        closing: &Closing<'_>,
    ) -> Result<(), Error> {
        let id = subject_memory(item)?;
        let memory = MemoryRepo::new()
            .get(self.store, scope, id)
            .await?
            .ok_or_else(|| Error::NotFound(format!("memory {id} is not in this scope")))?;
        if memory.status != Status::Quarantined {
            return Err(Error::Conflict(format!(
                "memory {id} is {} and only a quarantined memory can be rejected",
                memory.status.label()
            )));
        }
        let authority = Authority::of(closing.by.clone()).because("review_reject");
        let eraser = Eraser::new();
        let prepared = eraser
            .prepare_erase(self.store, scope, id, false, &authority, closing.now)
            .await?;
        // The erasure and the item's close commit together (D-9): a failure
        // of either leaves the memory quarantined and the item open, so the
        // reconciliation never withdraws an item for a memory that a
        // rejection erased.
        let mut txn = TxnBuilder::new();
        let staged = Eraser::stage_erase(&mut txn, prepared)?;
        txn.push(closing.statement(staged.decision.as_str())?);
        self.store.txn(txn.into_statements()).await?;
        // The erasure Decision is handed to the outbox after its transaction
        // commits, from the durable receipt that transaction wrote. A failed
        // hand-off is retried by repeating this call.
        eraser
            .erase(
                self.store,
                self.ledger,
                &Erasure::new(scope, id, &authority, closing.now),
            )
            .await?;
        Ok(())
    }

    /// Contradiction, keep one edge (B-4).
    async fn keep_edge(
        &self,
        scope: &Scope,
        item: &ReviewItem,
        closing: &Closing<'_>,
        survivor: &str,
    ) -> Result<(), Error> {
        let (pair, _) = contradiction_edges(self.store, closing.scope_id, item).await?;
        let loser = if survivor == pair.edge_a {
            &pair.edge_b
        } else if survivor == pair.edge_b {
            &pair.edge_a
        } else {
            return Err(Error::Validation(format!(
                "the surviving edge must be {} or {} of contradiction {}; got {survivor}",
                pair.edge_a, pair.edge_b, item.subject
            )));
        };
        let at = sql_seconds(closing.now)?;
        let decision = decide(
            "review.contradiction",
            item,
            scope,
            closing.by,
            "a contradiction was resolved by keeping one edge",
            &Resolution::KeepEdge {
                survivor: survivor.to_owned(),
                reason: closing.reason.unwrap_or_default().to_owned(),
            },
        )?;
        let mut txn = TxnBuilder::new();
        txn.push(DecisionOutbox::stage(scope, &decision, closing.now)?);
        txn.push(require_active_edge(closing.scope_id, survivor));
        txn.push(require_active_edge(closing.scope_id, loser));
        // The loser stops holding when the reviewer decided, never before it
        // began, and never later than an end it already had (D-7); nothing is
        // deleted (017 FR-005). An edge no longer active when this commits
        // writes NULL into the NOT NULL status, aborting the whole
        // transaction, so the recorded Decision never closes an item whose
        // act did not happen (FR-003). The outbox insert rolls back too.
        txn.push(Statement::with_params(
            "UPDATE edge SET
                 status = CASE WHEN status = 'active' THEN 'superseded' ELSE NULL END,
                 valid_until = MIN(COALESCE(valid_until, MAX(valid_from, ?3)), MAX(valid_from, ?3))
             WHERE scope_id = ?1 AND edge_id = ?2",
            vec![
                Value::from(closing.scope_id),
                Value::from(loser.as_str()),
                Value::Integer(at),
            ],
        ));
        stage_review_sources(&mut txn, closing.scope_id.as_str(), closing.item_id);
        txn.push(close_contradiction(closing.scope_id, &item.subject));
        txn.push(closing.statement(decision.id.as_str())?);
        self.store.txn(txn.into_statements()).await?;
        Ok(())
    }

    /// Contradiction, both were true in their own period (B-4).
    async fn disjoint(
        &self,
        scope: &Scope,
        item: &ReviewItem,
        closing: &Closing<'_>,
        boundary: UnixSeconds,
    ) -> Result<(), Error> {
        let (pair, edges) = contradiction_edges(self.store, closing.scope_id, item).await?;
        let [first, second] = order_by_start(edges, &pair)?;
        let meet = sql_seconds(boundary)?;
        let latest_start = first.valid_from.max(second.valid_from);
        let earliest_end = first
            .valid_until
            .unwrap_or(i64::MAX)
            .min(second.valid_until.unwrap_or(i64::MAX));
        if meet <= first.valid_from || meet < latest_start || meet >= earliest_end {
            return Err(Error::Validation(format!(
                "the boundary must fall after the earlier edge begins ({}) and inside the \
                 period both edges claim, from {latest_start} up to but not including {}; \
                 got {meet}",
                first.valid_from,
                if earliest_end == i64::MAX {
                    "no end".to_owned()
                } else {
                    earliest_end.to_string()
                },
            )));
        }
        let decision = decide(
            "review.contradiction",
            item,
            scope,
            closing.by,
            "a contradiction was resolved as two disjoint periods",
            &Resolution::Disjoint {
                boundary,
                reason: closing.reason.unwrap_or_default().to_owned(),
            },
        )?;
        let mut txn = TxnBuilder::new();
        txn.push(DecisionOutbox::stage(scope, &decision, closing.now)?);
        // As in `keep_edge`: an edge no longer active, or gone, aborts the
        // transaction.
        txn.push(require_active_edge(closing.scope_id, &first.edge_id));
        txn.push(require_active_edge(closing.scope_id, &second.edge_id));
        txn.push(Statement::with_params(
            "UPDATE edge SET valid_until = ?3,
                 status = CASE WHEN status = 'active' THEN status ELSE NULL END
             WHERE scope_id = ?1 AND edge_id = ?2",
            vec![
                Value::from(closing.scope_id),
                Value::from(first.edge_id.as_str()),
                Value::Integer(meet),
            ],
        ));
        txn.push(Statement::with_params(
            "UPDATE edge SET valid_from = ?3,
                 status = CASE WHEN status = 'active' THEN status ELSE NULL END
             WHERE scope_id = ?1 AND edge_id = ?2",
            vec![
                Value::from(closing.scope_id),
                Value::from(second.edge_id.as_str()),
                Value::Integer(meet),
            ],
        ));
        stage_review_sources(&mut txn, closing.scope_id.as_str(), closing.item_id);
        txn.push(close_contradiction(closing.scope_id, &item.subject));
        txn.push(closing.statement(decision.id.as_str())?);
        self.store.txn(txn.into_statements()).await?;
        Ok(())
    }
}

/// What closing an item writes.
pub(crate) struct Closing<'a> {
    pub(crate) scope_id: &'a ScopeId,
    pub(crate) item_id: &'a str,
    pub(crate) by: &'a Sub,
    pub(crate) now: UnixSeconds,
    pub(crate) resolution: &'a str,
    pub(crate) reason: Option<&'a str>,
}

impl Closing<'_> {
    /// The statement that resolves the item, naming the Decision.
    fn statement(&self, decision: &str) -> Result<Statement, Error> {
        Ok(Statement::with_params(
            // An item no longer open writes NULL into the NOT NULL state,
            // aborting the whole transaction: a concurrent resolution or
            // withdrawal never lets a second act commit beside it (FR-003).
            "UPDATE review_item
             SET state = CASE WHEN state = 'open' THEN 'resolved' ELSE NULL END,
                 resolved_by = ?3, resolved_at = ?4,
                 resolution = ?5, reason = ?6, decision_id = ?7
             WHERE scope_id = ?1 AND item_id = ?2",
            vec![
                Value::from(self.scope_id),
                Value::from(self.item_id),
                Value::from(self.by.as_str()),
                Value::Integer(sql_seconds(self.now)?),
                Value::from(self.resolution),
                Value::from(self.reason.map(str::to_owned)),
                Value::from(decision),
            ],
        ))
    }
}

#[derive(Debug, Deserialize)]
struct SubjectRow {
    subject: String,
}

#[derive(Debug, Deserialize)]
struct CountRow {
    count: i64,
}

#[derive(Debug, Deserialize)]
struct PairRow {
    edge_a: String,
    edge_b: String,
    subject: String,
    predicate: String,
    status: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct EdgeRow {
    pub(crate) edge_id: String,
    pub(crate) valid_from: i64,
    pub(crate) valid_until: Option<i64>,
    pub(crate) status: String,
}

/// A statement that aborts its transaction unless `edge` is an active edge
/// of the scope when it commits: it then inserts a review item with a NULL
/// scope, which the NOT NULL column refuses. A resolution therefore never
/// records an act on an edge that a concurrent change retired or removed
/// (FR-003).
fn require_active_edge(scope_id: &ScopeId, edge: &str) -> Statement {
    Statement::with_params(
        "INSERT INTO review_item (item_id, scope_id, kind, subject, created, state)
         SELECT ?2, NULL, 'contradiction', '', 0, 'open'
         WHERE NOT EXISTS (SELECT 1 FROM edge
                           WHERE scope_id = ?1 AND edge_id = ?2 AND status = 'active')",
        vec![Value::from(scope_id), Value::from(edge)],
    )
}

/// Withdraw open items whose subject no longer needs a person (D-4), one
/// statement per kind that can lapse. Each binds the scope as `?1` and the
/// withdrawal time as `?2`, which it records as `resolved_at`.
const WITHDRAW_SQL: [&str; 7] = [
    "UPDATE review_item SET state = 'withdrawn', resolved_at = ?2
     WHERE scope_id = ?1 AND state = 'open' AND kind = 'quarantine'
       AND NOT EXISTS (SELECT 1 FROM memory m WHERE m.scope_id = ?1
                       AND m.id = review_item.subject AND m.status = 'quarantined')",
    "UPDATE review_item SET state = 'withdrawn', resolved_at = ?2
     WHERE scope_id = ?1 AND state = 'open' AND kind = 'contradiction'
       AND NOT EXISTS (SELECT 1 FROM contradiction c WHERE c.scope_id = ?1
                       AND c.contradiction_id = review_item.subject AND c.status = 'open')",
    "UPDATE review_item SET state = 'withdrawn', resolved_at = ?2
     WHERE scope_id = ?1 AND state = 'open' AND kind = 'promotion_request'
       AND NOT EXISTS (SELECT 1 FROM memory m WHERE m.scope_id = ?1
                       AND m.id = review_item.subject AND m.status = 'active'
                       AND m.trust <> 'instruction')",
    "UPDATE review_item SET state = 'withdrawn', resolved_at = ?2
     WHERE scope_id = ?1 AND state = 'open' AND kind = 'stale_memory'
       AND NOT EXISTS (SELECT 1 FROM memory m WHERE m.scope_id = ?1
                       AND m.id = review_item.subject AND m.status = 'active'
                       AND m.updated < review_item.created)",
    "UPDATE review_item SET state = 'withdrawn', resolved_at = ?2
     WHERE scope_id = ?1 AND state = 'open' AND kind = 'near_duplicate'
       AND (SELECT COUNT(*) FROM memory m WHERE m.scope_id = ?1 AND m.status = 'active'
            AND m.id IN (substr(review_item.subject, 1, instr(review_item.subject, '+') - 1),
                         substr(review_item.subject, instr(review_item.subject, '+') + 1))
            AND m.updated < review_item.created) < 2",
    "UPDATE review_item SET state = 'withdrawn', resolved_at = ?2
     WHERE scope_id = ?1 AND state = 'open' AND kind = 'stated_end'
       AND NOT EXISTS (SELECT 1 FROM memory m WHERE m.scope_id = ?1
                       AND m.id = review_item.subject AND m.status = 'active'
                       AND m.valid_until IS NULL AND m.updated < review_item.created)",
    "UPDATE review_item SET state = 'withdrawn', resolved_at = ?2
     WHERE scope_id = ?1 AND state = 'open' AND kind = 'wrong_kind'
       AND NOT EXISTS (SELECT 1 FROM memory m WHERE m.scope_id = ?1
                       AND m.id = review_item.subject AND m.status = 'active'
                       AND m.updated < review_item.created)",
];

fn open_statement(
    scope_id: &ScopeId,
    kind: ReviewKind,
    subject: &str,
    requested_by: Option<&Sub>,
    at: i64,
) -> Statement {
    Statement::with_params(
        "INSERT INTO review_item
           (item_id, scope_id, kind, subject, created, state, requested_by)
         VALUES (?1, ?2, ?3, ?4, ?5, 'open', ?6)
         ON CONFLICT DO NOTHING",
        vec![
            Value::from(format!("rvw-{}", Uuid::now_v7().simple())),
            Value::from(scope_id),
            Value::from(kind.label()),
            Value::from(subject),
            Value::Integer(at),
            Value::from(requested_by.map(|sub| sub.as_str().to_owned())),
        ],
    )
}

/// The subject of a near-duplicate item (034 D-26).
pub(crate) fn pair_subject(earlier: MemoryId, later: MemoryId) -> String {
    format!("{earlier}+{later}")
}

/// Stage the embedding of a memory that is active again, and put work back that
/// was given up while it was not.
pub(crate) fn stage_embedding(
    txn: &mut TxnBuilder,
    scope_id: &ScopeId,
    id: MemoryId,
    target: &EmbeddingTarget,
    now: UnixSeconds,
) -> Result<(), Error> {
    let Some(model) = target.model() else {
        return Ok(());
    };
    stage_active_embedding(txn, scope_id.as_str(), id, model, now)?;
    let receipt = ReceiptKey::new(scope_id.as_str(), EMBEDDING_NAMESPACE, id.to_string())?;
    let key = ProcessingKey::new(
        receipt,
        model.revision,
        embedding_processor(model.revision),
        &model.model_id,
    )?;
    Work::requeue(txn, &key, now);
    Ok(())
}

/// Whether an open contradiction rests on the memory `?2` or `?3`.
const CONTRADICTED: &str = "EXISTS (SELECT 1 FROM contradiction c
    JOIN edge_source s ON s.scope_id = c.scope_id AND s.edge_id IN (c.edge_a, c.edge_b)
    WHERE c.scope_id = ?1 AND c.status = 'open' AND s.memory_id IN (?2, ?3))";

/// Whether a promotion of the memory `?3` waits for an answer.
const REQUESTED: &str = "EXISTS (SELECT 1 FROM review_item r
    WHERE r.scope_id = ?1 AND r.state = 'open' AND r.kind = 'promotion_request'
      AND r.subject = ?3)";

#[derive(Debug, Deserialize)]
struct OpenRow {
    contradicted: i64,
    requested: i64,
}

fn pair_params(scope_id: &ScopeId, earlier: MemoryId, later: MemoryId) -> Vec<Value> {
    vec![
        Value::from(scope_id),
        Value::from(earlier.to_string()),
        Value::from(later.to_string()),
    ]
}

/// Abort the transaction unless `id` is active and has not changed since a
/// person was asked about it at `asked`: a NULL status is refused. It repeats
/// the reader's check where nothing can come between.
fn as_shown(scope_id: &ScopeId, id: MemoryId, asked: UnixSeconds) -> Result<Statement, Error> {
    Ok(Statement::with_params(
        "UPDATE memory SET status = CASE WHEN status = 'active' AND updated < ?3 THEN status END
         WHERE scope_id = ?1 AND id = ?2",
        vec![
            Value::from(scope_id),
            Value::from(id.to_string()),
            Value::Integer(sql_seconds(asked)?),
        ],
    ))
}

/// The two memories a near-duplicate item names, the earlier one first: its
/// subject is their ids joined by `+` (034 D-26).
fn pair_of(subject: &str) -> Result<(MemoryId, MemoryId), Error> {
    subject
        .split_once('+')
        .and_then(|(a, b)| Some((MemoryId::parse(a).ok()?, MemoryId::parse(b).ok()?)))
        .ok_or_else(|| Error::Integrity("a near-duplicate names no pair of memories".to_owned()))
}

/// Stage that `by` supersedes the active `memory`, whose record was read as
/// `record`. The transaction aborts when either changed: a memory must not
/// point at one that is no longer active. An active memory has no successor,
/// so no cycle can close.
pub(crate) fn stage_supersede(
    txn: &mut TxnBuilder,
    scope: &Scope,
    mut memory: Memory,
    record: &str,
    by: MemoryId,
    now: UnixSeconds,
) -> Result<(), Error> {
    let scope_id = ScopeId::of(scope);
    let prior = memory.status;
    memory.status = Status::Superseded(by);
    memory.updated = now;
    txn.push(memory_update(&scope_id, &memory, prior.label(), record)?);
    txn.push(Statement::with_params(
        "UPDATE memory SET superseded_by = ?3, status = CASE WHEN EXISTS (
             SELECT 1 FROM memory s WHERE s.scope_id = ?1 AND s.id = ?3 AND s.status = 'active')
             THEN status END
         WHERE scope_id = ?1 AND id = ?2",
        vec![
            Value::from(&scope_id),
            Value::from(memory.id.to_string()),
            Value::from(by.to_string()),
        ],
    ));
    Counters::adjust(txn, &scope_id, memory.kind, &prior, -1);
    Counters::adjust(txn, &scope_id, memory.kind, &memory.status, 1);
    Ok(())
}

fn close_contradiction(scope_id: &ScopeId, id: &str) -> Statement {
    Statement::with_params(
        "UPDATE contradiction SET status = 'resolved'
         WHERE scope_id = ?1 AND contradiction_id = ?2 AND status = 'open'",
        vec![Value::from(scope_id), Value::from(id)],
    )
}

/// The statement that writes a changed memory record, guarded by the record
/// the caller read and the status it expects (the supersession pattern of
/// 014 B-3): a lost race makes the `record` column `NULL`, which the schema
/// refuses, and the transaction rolls back as a conflict.
pub(crate) fn memory_update(
    scope_id: &ScopeId,
    memory: &Memory,
    expected_status: &str,
    expected_record: &str,
) -> Result<Statement, Error> {
    Ok(Statement::with_params(
        "UPDATE memory SET status = ?1, trust = ?2,
             record = CASE WHEN record = ?3 AND status = ?4 THEN ?5 ELSE NULL END,
             updated = ?6
         WHERE scope_id = ?7 AND id = ?8",
        vec![
            Value::from(memory.status.label()),
            Value::from(memory.trust.label()),
            Value::from(expected_record),
            Value::from(expected_status),
            Value::from(encode(memory)?),
            Value::Integer(sql_seconds(memory.updated)?),
            Value::from(scope_id),
            Value::from(memory.id.to_string()),
        ],
    ))
}

#[derive(Debug, Deserialize)]
struct EndRow {
    id: String,
    valid_until: i64,
}

#[derive(Debug, Deserialize)]
struct RecordRow {
    record: String,
}

/// The memory `id` of `scope` and the exact record text it was read from.
///
/// The text is what [`memory_update`] compares the row against, so a change
/// commits only over the record that was read: a record another writer
/// formatted differently still matches itself, where a re-encoding of the
/// decoded memory would not.
pub(crate) async fn load(
    store: &StoreHandle,
    scope: &Scope,
    id: MemoryId,
) -> Result<Option<(Memory, String)>, Error> {
    let rows: Vec<RecordRow> = store
        .query_consistent(
            "SELECT record FROM memory WHERE scope_id = ?1 AND id = ?2",
            vec![
                Value::from(&ScopeId::of(scope)),
                Value::from(id.to_string()),
            ],
        )
        .await?;
    rows.into_iter()
        .next()
        .map(|row| {
            let memory = serde_json::from_str(&row.record).map_err(|error| {
                Error::Integrity(format!(
                    "memory {id} holds a record that does not decode: {error}"
                ))
            })?;
            Ok((memory, row.record))
        })
        .transpose()
}

/// The stored form of a memory record (012 D-3): written to the `record`
/// column, never sent out. Bodies leave only through 019's envelope.
fn encode(record: &Memory) -> Result<String, Error> {
    serde_json::to_string(record).map_err(|error| {
        Error::Validation(format!("memory {} does not serialize: {error}", record.id))
    })
}

pub(crate) fn sql_seconds(at: AicortexTime) -> Result<i64, Error> {
    i64::try_from(at.get()).map_err(|_| {
        Error::Validation(format!(
            "time {} is beyond what the store can hold",
            at.get()
        ))
    })
}

fn subject_memory(item: &ReviewItem) -> Result<MemoryId, Error> {
    MemoryId::parse(&item.subject)
        .map_err(|_| Error::Integrity(format!("review item {} names no memory", item.id)))
}

fn validate_reason(resolution: &Resolution) -> Result<(), Error> {
    let Some(reason) = resolution.reason() else {
        return Ok(());
    };
    let length = reason.chars().count();
    if reason.trim().is_empty() || length > MAX_REASON_CHARS {
        return Err(Error::Validation(format!(
            "a {} resolution needs a reason of 1 to {MAX_REASON_CHARS} characters; got {length}",
            resolution.label()
        )));
    }
    if reason.chars().any(char::is_control) {
        return Err(Error::Validation(
            "a reason must not carry control characters".to_owned(),
        ));
    }
    Ok(())
}

fn parse_cursor(cursor: &str) -> Result<(i64, String), Error> {
    cursor
        .split_once('.')
        .and_then(|(created, id)| {
            let created = created
                .parse::<i64>()
                .ok()
                .filter(|created| *created >= 0)?;
            (id.starts_with("rvw-") && id.len() <= 64).then(|| (created, id.to_owned()))
        })
        .ok_or_else(|| {
            Error::Validation("cursor must be the value a previous review page returned".to_owned())
        })
}

fn count_of(rows: Vec<CountRow>) -> Result<u64, Error> {
    let row = rows
        .into_iter()
        .next()
        .ok_or_else(|| Error::Integrity("a COUNT returned no row".to_owned()))?;
    u64::try_from(row.count).map_err(|_| Error::Integrity("a count is negative".to_owned()))
}

async fn item_in(
    store: &StoreHandle,
    scope_id: &ScopeId,
    id: &str,
) -> Result<Option<ReviewItem>, Error> {
    let rows: Vec<ItemRow> = store
        .query_consistent(
            format!("SELECT {ITEM_COLUMNS} FROM review_item WHERE scope_id = ?1 AND item_id = ?2"),
            vec![Value::from(scope_id), Value::from(id)],
        )
        .await?;
    rows.into_iter()
        .next()
        .map(ReviewItem::try_from)
        .transpose()
}

async fn contradiction_in(
    store: &StoreHandle,
    scope_id: &ScopeId,
    id: &str,
) -> Result<Option<(ContradictionPair, String)>, Error> {
    let rows: Vec<PairRow> = store
        .query_consistent(
            "SELECT edge_a, edge_b, subject, predicate, status FROM contradiction
             WHERE scope_id = ?1 AND contradiction_id = ?2",
            vec![Value::from(scope_id), Value::from(id)],
        )
        .await?;
    Ok(rows.into_iter().next().map(|row| {
        (
            ContradictionPair {
                edge_a: row.edge_a,
                edge_b: row.edge_b,
                subject: row.subject,
                predicate: row.predicate,
            },
            row.status,
        )
    }))
}

/// The contradiction an item is about and its two edges, both active.
async fn contradiction_edges(
    store: &StoreHandle,
    scope_id: &ScopeId,
    item: &ReviewItem,
) -> Result<(ContradictionPair, Vec<EdgeRow>), Error> {
    let (pair, status) = contradiction_in(store, scope_id, &item.subject)
        .await?
        .ok_or_else(|| {
            Error::NotFound(format!(
                "contradiction {} is not in this scope",
                item.subject
            ))
        })?;
    if status != "open" {
        return Err(Error::Conflict(format!(
            "contradiction {} is {status} and only an open one can be resolved",
            item.subject
        )));
    }
    let edges: Vec<EdgeRow> = store
        .query_consistent(
            "SELECT edge_id, valid_from, valid_until, status FROM edge
             WHERE scope_id = ?1 AND edge_id IN (?2, ?3) ORDER BY edge_id",
            vec![
                Value::from(scope_id),
                Value::from(pair.edge_a.as_str()),
                Value::from(pair.edge_b.as_str()),
            ],
        )
        .await?;
    if edges.len() != 2 || edges.iter().any(|edge| edge.status != "active") {
        return Err(Error::Conflict(format!(
            "both edges of contradiction {} must be active to resolve it",
            item.subject
        )));
    }
    Ok((pair, edges))
}

/// The two edges earlier first, ties by id.
fn order_by_start(
    mut edges: Vec<EdgeRow>,
    pair: &ContradictionPair,
) -> Result<[EdgeRow; 2], Error> {
    edges.sort_by(|a, b| (a.valid_from, &a.edge_id).cmp(&(b.valid_from, &b.edge_id)));
    let mut edges = edges.into_iter();
    match (edges.next(), edges.next(), edges.next()) {
        (Some(first), Some(second), None) => Ok([first, second]),
        _ => Err(Error::Integrity(format!(
            "contradiction between {} and {} does not have two edges",
            pair.edge_a, pair.edge_b
        ))),
    }
}

/// Build and validate the Decision for a resolution (B-3, B-4).
///
/// For a contradiction it says what was chosen: the edge that was kept, or the
/// second the two periods meet (D-15).
///
/// The id is derived from the item. A failed act rolls back its Decision,
/// and the item guard refuses a second resolution after commit.
pub(crate) fn decide(
    kind: &str,
    item: &ReviewItem,
    scope: &Scope,
    by: &Sub,
    summary: &str,
    resolution: &Resolution,
) -> Result<Decision, Error> {
    let id = format!("{kind}-{}", item.id);
    let mut payload = serde_json::json!({
        "scope": scope.to_string(),
        "item": item.id,
        "review_kind": item.kind.label(),
        "subject": item.subject,
        "resolution": resolution.label(),
        "reason_code": resolution.reason_code().label(),
    });
    if let Some(payload) = payload.as_object_mut() {
        match resolution {
            Resolution::KeepEdge { survivor, .. } => {
                payload.insert("kept_edge".to_owned(), survivor.as_str().into());
            }
            Resolution::Disjoint { boundary, .. } => {
                payload.insert("boundary".to_owned(), boundary.get().into());
            }
            _ => {}
        }
    }
    let decision = Decision::new(
        DecisionId::new(id.clone()),
        DecisionKind::new(kind),
        by.clone(),
        Outcome::Allow,
        summary,
    )
    .with_payload(payload);
    validate_decision(&decision)?;
    Ok(decision)
}

/// Close an item whose resolution has no act beyond its Decision.
///
/// The close and the reference to the memory the item names commit together
/// with its outbox Decision (spec 024 B-3, B-7). An item whose subject is not
/// a memory id has no memory to reference.
async fn close_only(
    store: &StoreHandle,
    scope: &Scope,
    item: &ReviewItem,
    closing: &Closing<'_>,
    decision: &Decision,
    kind: RefKind,
) -> Result<(), Error> {
    let mut txn = TxnBuilder::new();
    txn.push(DecisionOutbox::stage(scope, decision, closing.now)?);
    if let Ok(memory) = MemoryId::parse(&item.subject) {
        DecisionRefRepo::stage(
            &mut txn,
            scope,
            memory,
            decision.id.as_str(),
            kind,
            closing.now,
        );
    }
    txn.push(closing.statement(decision.id.as_str())?);
    store.txn(txn.into_statements()).await?;
    Ok(())
}
