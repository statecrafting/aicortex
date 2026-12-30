//! What is reported and moves nothing (spec 045 B-2, B-8, D-37).
//!
//! A report is an event without a version. It is kept with the bytes it arrived in,
//! whatever its kind says, and no code here reaches the rules by which a request
//! moves. The answer says how what it is about stands, as far as its sender may see.
//!
//! Reports have a limit of their own, so that no number of them takes the place of a
//! request or a step. What counts is a report with its bytes; the line of one whose bytes
//! are gone stays, and has a limit too (D-49).

use core::sync::atomic::{AtomicU64, Ordering};
use std::collections::BTreeSet;

use aicortex_types::{CoordinationKind, CoordinationRole, RequestRef, Scope, WorkState};
use rahi_store::{StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, UnixSeconds};
use serde::Deserialize;

use crate::coordination_findings::about;
use crate::coordination_read::Read;
use crate::coordination_refusal;
use crate::coordination_repo::{
    Denial, Desk, Earlier, Grant, MAX_ATTEMPTS, Occurrence, Sender, broken, head, lease_key,
    project, read_count,
};
use crate::coordination_settling::Settling;
use crate::{ReadStore, ScopeId};

/// The most reports that one scope keeps with the bytes they came in.
pub const MAX_REPORTS: u32 = 10_000;
/// The most reports that one scope has a line of, with their bytes or without.
pub const MAX_REPORT_LINES: u32 = 100_000;
/// The most findings that one report brings.
pub const MAX_FINDINGS: usize = 64;

/// What a scope that is full is full of.
const FULL: &str = "reports";
/// The same, when it is full of the lines of reports.
const FULL_OF_LINES: &str = "lines of reports";

/// How many reports a scope has. Imported history is none (D-45).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct ReportCount {
    /// Those whose bytes are there.
    pub kept: u64,
    /// All of them.
    pub lines: u64,
}

/// The reports that this process refused because a scope was full.
static REFUSED: AtomicU64 = AtomicU64::new(0);

/// How what a report is about stands when it is answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Relation {
    /// It names the current revision of a request that is not closed.
    Current,
    /// A later revision replaced the one it names.
    EarlierRevision,
    /// It names the last revision of a request that is closed.
    Closed,
    /// The sender sees no such request, or not that revision.
    UnknownRequest,
    /// It is about no request.
    NoRequest,
}

impl Relation {
    /// The word for it.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::EarlierRevision => "earlier_revision",
            Self::Closed => "closed",
            Self::UnknownRequest => "unknown_request",
            Self::NoRequest => "no_request",
        }
    }
}

/// A report that is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reported {
    /// The place in the scope's order.
    pub seq: u64,
    /// When it was recorded.
    pub recorded: UnixSeconds,
    /// Whether these very bytes were recorded before.
    pub repeated: bool,
    /// How what it is about stands now.
    pub relation: Relation,
}

/// What people and programs report.
#[derive(Clone, Copy, Debug, Default)]
pub struct CoordinationReports;

/// What comes to be recorded beside the steps.
#[derive(Clone, Copy)]
enum Sent<'a> {
    Report(Occurrence<'a>),
    Settling(Settling<'a>),
}

pub(crate) enum Ruling {
    Write(TxnBuilder, Reported),
    Repeat(Reported),
}

impl CoordinationReports {
    /// Keep a report, once. It needs a grant in the scope, whichever. What the gate
    /// holds back is recorded as a Decision (D-38).
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] for a scope that is not a project; the store's error;
    /// [`Error::Integrity`] for a row that does not read. After an error it is not
    /// known whether it was recorded: the same bytes tell.
    pub async fn record(
        store: &StoreHandle,
        scope: &Scope,
        sender: &Sender,
        sent: Occurrence<'_>,
        now: UnixSeconds,
    ) -> Result<Read<Reported>, Error> {
        project(scope)?;
        let lease = store.lease(&lease_key(scope)).await?;
        let done = Self::attempts(store, scope, sender, Sent::Report(sent), now).await;
        lease.release().await;
        let full = |what| matches!(what, FULL | FULL_OF_LINES);
        if matches!(done, Ok(Read::Refused(Denial::Limit { what, .. })) if full(what)) {
            REFUSED.fetch_add(1, Ordering::Relaxed);
        }
        if let Ok(Read::Refused(Denial::Withheld { detector })) = &done {
            coordination_refusal::record(store, scope, sender, sent.original, detector, now)
                .await?;
        }
        done
    }

    /// Settle a conflict (B-7, D-42): of the findings that stand about one thing, one
    /// is kept, or none. It needs a resolver's grant, and a person where a request that one of
    /// them came with names a human decision.
    ///
    /// # Errors
    ///
    /// As [`Self::record`].
    pub async fn settle(
        store: &StoreHandle,
        scope: &Scope,
        sender: &Sender,
        settling: Settling<'_>,
        now: UnixSeconds,
    ) -> Result<Read<Reported>, Error> {
        project(scope)?;
        let lease = store.lease(&lease_key(scope)).await?;
        let done = Self::attempts(store, scope, sender, Sent::Settling(settling), now).await;
        lease.release().await;
        if let Ok(Read::Refused(Denial::Withheld { detector })) = &done {
            let original = settling.original;
            coordination_refusal::record(store, scope, sender, original, detector, now).await?;
        }
        done
    }

    async fn attempts(
        store: &StoreHandle,
        scope: &Scope,
        sender: &Sender,
        sent: Sent<'_>,
        now: UnixSeconds,
    ) -> Result<Read<Reported>, Error> {
        let id = ScopeId::of(scope);
        for _ in 0..MAX_ATTEMPTS {
            let Some(before) = head(store, &id).await? else {
                return Ok(Read::Refused(Denial::NoGrant));
            };
            let desk = Desk {
                store,
                scope: &id,
                owner: &scope.owner,
                head: &before,
                sender,
                now,
            };
            let ruling = match sent {
                Sent::Report(sent) => desk.report(sent).await?,
                Sent::Settling(settling) => desk.settle(settling).await?,
            };
            let answer = match ruling {
                Ok(Ruling::Write(txn, reported)) => {
                    let Err(error) = store.txn(txn.into_statements()).await else {
                        return Ok(Read::Found(reported));
                    };
                    if head(store, &id).await?.as_ref() == Some(&before) {
                        return Err(error);
                    }
                    continue;
                }
                Ok(Ruling::Repeat(reported)) => Read::Found(reported),
                Err(denial) => Read::Refused(denial),
            };
            // The reads were several. An answer holds only if nothing came between.
            if head(store, &id).await?.as_ref() == Some(&before) {
                return Ok(answer);
            }
        }
        Ok(Read::Refused(Denial::Busy))
    }

    /// How many reports a scope has.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn count(store: &impl ReadStore, scope_id: &str) -> Result<ReportCount, Error> {
        let rows: Vec<ReportCount> = store
            .query_consistent(
                "SELECT COUNT(o.object_id) AS kept, COUNT(*) AS lines
                 FROM coordination_event e LEFT JOIN coordination_object o
                     ON o.scope_id = e.scope_id AND o.object_id = e.original
                 WHERE e.scope_id = ?1 AND e.version IS NULL AND e.archived = 0
                     AND e.kind <> 'content-erased'",
                vec![Value::from(scope_id)],
            )
            .await?;
        Ok(rows.into_iter().next().unwrap_or_default())
    }

    /// The reports that this process refused, because a scope was full, since this
    /// was asked last.
    #[must_use]
    pub fn take_refused() -> u64 {
        REFUSED.swap(0, Ordering::Relaxed)
    }
}

impl Desk<'_> {
    async fn report(&self, sent: Occurrence<'_>) -> Result<Result<Ruling, Denial>, Error> {
        let grants = self.grants().await?;
        if grants.is_empty() {
            return Ok(Err(Denial::NoGrant));
        }
        let parts = sent.event.payload().parts();
        // Only this store says that something was erased.
        if parts.kind == CoordinationKind::ContentErased {
            return Ok(Err(Denial::Contradiction { field: "kind" }));
        }
        if self.erased(sent.event).await? {
            return Ok(Err(Denial::Erased));
        }
        let relation = match &parts.request {
            Some(request) => self.relation(request, &grants).await?,
            None => Relation::NoRequest,
        };
        match self.earlier(sent).await? {
            Earlier::Report { seq, recorded } => {
                return Ok(Ok(Ruling::Repeat(Reported {
                    seq,
                    recorded,
                    repeated: true,
                    relation,
                })));
            }
            Earlier::Step(_) | Earlier::Other => return Ok(Err(Denial::IdentityConflict)),
            Earlier::Nothing => {}
        }
        if sent.findings.len() > MAX_FINDINGS {
            return Ok(Err(Denial::Limit {
                what: "findings in a report",
                most: MAX_FINDINGS as u64,
            }));
        }
        let mut things = BTreeSet::new();
        for finding in sent.findings {
            let shown = finding.check_in(sent.event.payload()).is_ok();
            if !shown || !things.insert(about(finding)?) {
                return Ok(Err(Denial::Contradiction { field: "findings" }));
            }
        }
        let said = serde_json::to_value(sent.findings).map_err(|_| broken())?;
        if let Err(denial) = self.admitted(sent, Some(said)) {
            return Ok(Err(denial));
        }
        let count = CoordinationReports::count(self.store, self.scope.as_str()).await?;
        for (has, most, what) in [
            (count.kept, MAX_REPORTS, FULL),
            (count.lines, MAX_REPORT_LINES, FULL_OF_LINES),
        ] {
            let most = u64::from(most);
            if has >= most {
                return Ok(Err(Denial::Limit { what, most }));
            }
        }
        let Some(corrects) = self.corrects(sent).await? else {
            return Ok(Err(Denial::Contradiction {
                field: "supersedes",
            }));
        };
        let mut txn = self.recorded(sent, None)?;
        self.stage_findings(&mut txn, sent, &corrects).await?;
        Ok(Ok(Ruling::Write(txn, self.reported(relation)?)))
    }

    pub(crate) fn reported(&self, relation: Relation) -> Result<Reported, Error> {
        Ok(Reported {
            seq: read_count(self.seq()?)?,
            recorded: self.now,
            repeated: false,
            relation,
        })
    }

    /// The numbers of the reports whose findings this one corrects. `None` when it
    /// names one that is not the sender's own, which is no different from none.
    async fn corrects(&self, sent: Occurrence<'_>) -> Result<Option<BTreeSet<i64>>, Error> {
        #[derive(Deserialize)]
        struct Own {
            seq: i64,
        }
        let parts = sent.event.payload().parts();
        let mut corrects = BTreeSet::new();
        // Without findings it is history, and corrects nothing here.
        if parts.kind != CoordinationKind::ObservationCorrected || sent.findings.is_empty() {
            return Ok(Some(corrects));
        }
        for named in &parts.supersedes {
            let own: Vec<Own> = self
                .rows(
                    "SELECT seq FROM coordination_event WHERE scope_id = ?1 AND subject = ?2
                         AND client = ?3 AND source = ?4 AND event_id = ?5 AND version IS NULL",
                    vec![
                        Value::from(self.sender.subject.as_str()),
                        Value::from(self.client()),
                        Value::from(named.source.as_str()),
                        Value::from(named.id.as_str()),
                    ],
                )
                .await?;
            let Some(own) = own.first() else {
                return Ok(None);
            };
            corrects.insert(own.seq);
        }
        Ok(Some(corrects))
    }

    /// How the revision stands that a report names, for a sender that sees its
    /// request (D-27).
    async fn relation(&self, named: &RequestRef, grants: &[Grant]) -> Result<Relation, Error> {
        #[derive(Deserialize)]
        struct Row {
            work: String,
            newest: i64,
        }
        let everything = self.owns_scope()
            || grants.iter().any(|grant| {
                grant.is(CoordinationRole::Owner) || grant.is(CoordinationRole::Resolver)
            });
        let rows: Vec<Row> = self
            .rows(
                "SELECT r.work, (SELECT MAX(n.revision) FROM coordination_request n
                     WHERE n.scope_id = ?1 AND n.request_id = ?2) AS newest
                 FROM coordination_request r
                 WHERE r.scope_id = ?1 AND r.request_id = ?2 AND r.revision = ?3
                     AND (?4 = 1 OR EXISTS (SELECT 1 FROM coordination_delivery d
                         JOIN coordination_grant g ON g.scope_id = d.scope_id
                             AND g.repository = d.repository AND g.role = 'recipient'
                         WHERE d.scope_id = ?1 AND d.request_id = ?2
                             AND g.subject = ?5 AND g.client IN ('', ?6)))",
                vec![
                    Value::from(named.id.as_str()),
                    Value::from(named.revision.get()),
                    Value::from(everything),
                    Value::from(self.sender.subject.as_str()),
                    Value::from(self.client()),
                ],
            )
            .await?;
        let Some(row) = rows.into_iter().next() else {
            return Ok(Relation::UnknownRequest);
        };
        let work: WorkState = row.work.parse().map_err(|_| broken())?;
        Ok(if row.newest > i64::from(named.revision.get()) {
            Relation::EarlierRevision
        } else if work.is_terminal() {
            Relation::Closed
        } else {
            Relation::Current
        })
    }
}
