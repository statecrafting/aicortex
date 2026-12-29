//! What is reported and moves nothing (spec 045 B-2, B-8, D-37).
//!
//! A report is an event without a version. It is kept with the bytes it arrived in,
//! whatever its kind says, and no code here reaches the rules by which a request
//! moves. The answer says how what it is about stands, as far as its sender may see.
//!
//! Reports have a limit of their own, so that no number of them takes the place of a
//! request or a step. Nothing makes room for more yet.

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
use crate::{ReadStore, ScopeId};

/// The most reports that one scope keeps.
pub const MAX_REPORTS: u32 = 10_000;
/// The most findings that one report brings.
pub const MAX_FINDINGS: usize = 64;

/// What a scope that is full is full of.
const FULL: &str = "reports";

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

enum Ruling {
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
        let done = Self::attempts(store, scope, sender, sent, now).await;
        lease.release().await;
        if matches!(done, Ok(Read::Refused(Denial::Limit { what: FULL, .. }))) {
            REFUSED.fetch_add(1, Ordering::Relaxed);
        }
        if let Ok(Read::Refused(Denial::Withheld { detector })) = &done {
            coordination_refusal::record(store, scope, sender, sent.original, detector, now)
                .await?;
        }
        done
    }

    async fn attempts(
        store: &StoreHandle,
        scope: &Scope,
        sender: &Sender,
        sent: Occurrence<'_>,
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
            let answer = match desk.report(sent).await? {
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

    /// How many reports a scope keeps.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn count(store: &impl ReadStore, scope_id: &str) -> Result<u64, Error> {
        #[derive(Deserialize)]
        struct Count {
            count: i64,
        }
        let rows: Vec<Count> = store
            .query_consistent(
                "SELECT COUNT(*) AS count FROM coordination_event
                 WHERE scope_id = ?1 AND version IS NULL",
                vec![Value::from(scope_id)],
            )
            .await?;
        read_count(rows.first().map_or(0, |row| row.count))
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
        let kept = CoordinationReports::count(self.store, self.scope.as_str()).await?;
        if kept >= u64::from(MAX_REPORTS) {
            return Ok(Err(Denial::Limit {
                what: FULL,
                most: u64::from(MAX_REPORTS),
            }));
        }
        let reported = Reported {
            seq: read_count(self.seq()?)?,
            recorded: self.now,
            repeated: false,
            relation,
        };
        let mut txn = self.recorded(sent, None)?;
        self.stage_findings(&mut txn, sent).await?;
        Ok(Ok(Ruling::Write(txn, reported)))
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
