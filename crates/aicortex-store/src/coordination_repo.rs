//! How a request is created and moved in the store (spec 045 B-2 to B-5, D-25).
//!
//! [`CoordinationRepo::submit`] reads what the scope holds, lets
//! [`RequestState`] decide, and commits the event, the request, its deliveries,
//! its dependencies and one wakeup together or not at all.
//!
//! The commit holds only while the scope's head is the one that was read. That one
//! guard also covers what no guard on a request could: a grant that was taken away
//! meanwhile, and two requests that would wait for each other. The price is that
//! writes to one scope take turns. When the head has moved, all is read and decided
//! again, [`MAX_ATTEMPTS`] times at most.

use core::fmt;
use core::num::NonZeroU32;
use std::collections::{BTreeMap, BTreeSet};

use aicortex_gate::{SecretRules, normalize, secrets};
use aicortex_types::coordination_finding::Finding;
use aicortex_types::{
    CoordinationEvent, CoordinationKind, CoordinationParts, CoordinationRole, DeliveryState,
    RequestContent, RequestId, RequestRef, Scope, ScopeKind, WorkState,
};
use rahi_store::{Envelope, Outbox, Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, Revision, Sub, UnixSeconds};
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::coordination_fold::{
    Action, Assignee, Caller, Disposition, Expected, Presence, Refusal, RequestState, Stored,
    Transition, dependencies_without_cycle,
};
use crate::coordination_plans::ask;
use crate::coordination_refusal;
use crate::coordination_wakeups::FIRST_WAIT;
use crate::scope_repo::seconds_to_sql;
use crate::{ScopeId, hex_digest};

/// The most bytes one submission holds.
pub const MAX_ORIGINAL_BYTES: usize = 256 * 1024;
/// The most requests of one scope that are not closed.
pub const MAX_OPEN_REQUESTS: u32 = 1_000;
/// How often one submission is decided before the caller is asked to come back.
pub const MAX_ATTEMPTS: u32 = 5;
/// The kind of the wakeup that a write stages.
pub const WAKEUP_KIND: &str = "coordination";

/// Who submits, as the request was authenticated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sender {
    /// The subject.
    pub subject: Sub,
    /// The client, when a token named one.
    pub client: Option<String>,
    /// Who is behind the call.
    pub presence: Presence,
}

/// What a submission asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Asked {
    /// A new request.
    Create(Box<RequestContent>),
    /// A step of a request that exists.
    Act(Action),
}

/// What somebody sent, without asking for anything.
#[derive(Clone, Copy, Debug)]
pub struct Occurrence<'a> {
    /// What it says.
    pub event: &'a CoordinationEvent,
    /// What it found. A step finds nothing.
    pub findings: &'a [Finding],
    /// All the bytes it arrived in.
    pub original: &'a [u8],
}

/// One occurrence that asks for a change.
#[derive(Clone, Copy, Debug)]
pub struct Submission<'a> {
    /// What it says.
    pub event: &'a CoordinationEvent,
    /// What it wants.
    pub asked: &'a Asked,
    /// All the bytes it arrived in. A repeat is told from another occurrence by
    /// these, so they hold what `asked` was read from.
    pub original: &'a [u8],
}

impl<'a> Submission<'a> {
    const fn occurrence(&self) -> Occurrence<'a> {
        Occurrence {
            event: self.event,
            findings: &[],
            original: self.original,
        }
    }
}

/// What was recorded. A repeat of the submission gets the same one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Receipt {
    /// The place in the scope's order.
    pub seq: u64,
    /// The request and the revision that the step led to.
    pub request: RequestRef,
    /// The version it led to.
    pub version: u64,
    /// Where the work stood then.
    pub work: WorkState,
    /// When it was recorded.
    pub recorded: UnixSeconds,
}

/// What came of a submission.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Submitted {
    /// It is recorded, with the requests it waits for that the scope does not know.
    Recorded(Receipt, BTreeSet<RequestRef>),
    /// It was recorded before, by the same sender and with the same bytes.
    Repeated(Receipt),
    /// Nothing was written.
    Refused(Denial),
}

/// Why nothing was written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Denial {
    /// The sender was let into nothing here. It says no more than that.
    NoGrant,
    /// The rules refuse the step.
    Rule(Refusal),
    /// The sender used this source and id for other bytes.
    IdentityConflict,
    /// The scope has no such request, or not that revision.
    UnknownRequest,
    /// What the request says was erased, and nothing more is recorded of it.
    Erased,
    /// The scope has a request of that id.
    RequestExists,
    /// Nobody was let in as this recipient.
    NoSuchRecipient {
        /// Its position in the request.
        recipient: usize,
    },
    /// The event and what is asked, or the event and its sender, disagree.
    Contradiction {
        /// In which field.
        field: &'static str,
    },
    /// The gate holds a text back (013 B-4).
    Withheld {
        /// Which of its detectors.
        detector: String,
    },
    /// A limit is reached. Closing a request, taking a grant away or
    /// sending less makes room.
    Limit {
        /// Of what.
        what: &'static str,
        /// The most there may be.
        most: u64,
    },
    /// Other findings stand about the thing than those that were settled.
    OtherFindings,
    /// The consumer confirms more than it was served.
    NotServed,
    /// The consumer confirms past a revision that is for it and that nobody
    /// fetched.
    NotFetched(RequestRef),
    /// Others wrote to the scope each time. The same submission may be sent again.
    Busy,
}

impl Denial {
    /// Whether the same submission can succeed later without a change to it.
    #[must_use]
    pub const fn is_retryable(&self) -> bool {
        matches!(self, Self::Busy)
    }
}

impl From<Refusal> for Denial {
    fn from(refusal: Refusal) -> Self {
        Self::Rule(refusal)
    }
}

impl fmt::Display for Denial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoGrant => f.write_str("this needs a grant in the scope"),
            Self::Rule(refusal) => refusal.fmt(f),
            Self::IdentityConflict => {
                f.write_str("this source and id were used for another submission")
            }
            Self::UnknownRequest => f.write_str("the scope has no such request"),
            Self::Erased => f.write_str("what this request says was erased"),
            Self::RequestExists => f.write_str("the scope has a request of that id"),
            Self::NoSuchRecipient { recipient } => {
                write!(f, "nobody has a grant as recipient {recipient}")
            }
            Self::Contradiction { field } => write!(f, "{field} disagrees with the rest"),
            Self::Withheld { detector } => write!(f, "the gate holds a text back: {detector}"),
            Self::Limit { what, most } => write!(f, "over the limit of {most} {what}"),
            Self::OtherFindings => f.write_str("other findings stand about this by now"),
            Self::NotServed => f.write_str("this is beyond what the consumer was served"),
            Self::NotFetched(request) => write!(
                f,
                "revision {} of {} is for this consumer and was not fetched",
                request.revision, request.id
            ),
            Self::Busy => f.write_str("the scope is being written to; send this again"),
        }
    }
}

impl core::error::Error for Denial {}

/// A submission that is decided and not committed.
#[derive(Debug)]
pub struct Prepared {
    scope: ScopeId,
    head: Head,
    receipt: Receipt,
    unknown: BTreeSet<RequestRef>,
    txn: TxnBuilder,
}

/// What reading the scope led to.
#[derive(Debug)]
pub enum Decided {
    /// It can be committed.
    Ready(Box<Prepared>),
    /// There is nothing to commit.
    Answer(Submitted),
    /// Somebody wrote to the scope while it was read.
    Moved,
}

/// The requests of a scope.
#[derive(Clone, Copy, Debug, Default)]
pub struct CoordinationRepo;

impl CoordinationRepo {
    /// Do what `submission` asks for, once. What the gate holds back is recorded as a
    /// Decision (D-38), and no other refusal leaves anything.
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] for a scope that is not a project; the store's error;
    /// [`Error::Integrity`] for a row that does not read. After an error it is not
    /// known whether the step was recorded: the same submission tells.
    pub async fn submit(
        store: &StoreHandle,
        scope: &Scope,
        sender: &Sender,
        submission: Submission<'_>,
        now: UnixSeconds,
    ) -> Result<Submitted, Error> {
        project(scope)?;
        // The lease only makes writers queue. What holds is the guard.
        let lease = store.lease(&lease_key(scope)).await?;
        let done = Self::attempts(store, scope, sender, submission, now).await;
        lease.release().await;
        if let Ok(Submitted::Refused(Denial::Withheld { detector })) = &done {
            let original = submission.original;
            coordination_refusal::record(store, scope, sender, original, detector, now).await?;
        }
        done
    }

    async fn attempts(
        store: &StoreHandle,
        scope: &Scope,
        sender: &Sender,
        submission: Submission<'_>,
        now: UnixSeconds,
    ) -> Result<Submitted, Error> {
        for _ in 0..MAX_ATTEMPTS {
            match Self::prepare(store, scope, sender, submission, now).await? {
                Decided::Answer(answer) => return Ok(answer),
                Decided::Ready(prepared) => {
                    if let Some(done) = Self::commit(store, *prepared).await? {
                        return Ok(done);
                    }
                }
                Decided::Moved => {}
            }
        }
        Ok(Submitted::Refused(Denial::Busy))
    }

    /// Read the scope and decide, and write nothing.
    ///
    /// # Errors
    ///
    /// As [`CoordinationRepo::submit`].
    pub async fn prepare(
        store: &StoreHandle,
        scope: &Scope,
        sender: &Sender,
        submission: Submission<'_>,
        now: UnixSeconds,
    ) -> Result<Decided, Error> {
        project(scope)?;
        let id = ScopeId::of(scope);
        let Some(head) = head(store, &id).await? else {
            return Ok(Decided::Answer(Submitted::Refused(Denial::NoGrant)));
        };
        let desk = Desk {
            store,
            scope: &id,
            owner: &scope.owner,
            head: &head,
            sender,
            now,
        };
        let answer = match desk.decide(submission).await? {
            Ok(Ruling::Commit(prepared)) => return Ok(Decided::Ready(prepared)),
            Ok(Ruling::Repeat(receipt)) => Submitted::Repeated(receipt),
            Err(denial) => Submitted::Refused(denial),
        };
        // The reads were several. An answer holds only if nothing came between.
        if self::head(store, &id).await?.as_ref() == Some(&head) {
            Ok(Decided::Answer(answer))
        } else {
            Ok(Decided::Moved)
        }
    }

    /// Commit what was decided. `None` when the scope was written to since, and
    /// nothing is committed.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn commit(
        store: &StoreHandle,
        prepared: Prepared,
    ) -> Result<Option<Submitted>, Error> {
        let Err(error) = store.txn(prepared.txn.into_statements()).await else {
            let done = Submitted::Recorded(prepared.receipt, prepared.unknown);
            return Ok(Some(done));
        };
        if head(store, &prepared.scope).await?.as_ref() == Some(&prepared.head) {
            return Err(error);
        }
        // Also when this very commit went through and only its answer was lost:
        // the next attempt then finds the event and repeats its receipt.
        Ok(None)
    }
}

/// The lease that writers to a scope's coordination queue for.
pub(crate) fn lease_key(scope: &Scope) -> String {
    format!("aicortex.coordination.{}", ScopeId::of(scope))
}

pub(crate) fn project(scope: &Scope) -> Result<(), Error> {
    if matches!(scope.kind, ScopeKind::Project { .. }) {
        return Ok(());
    }
    Err(Error::Validation(
        "coordination lives in a project scope".to_owned(),
    ))
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub(crate) struct Head {
    epoch: String,
    pub(crate) seq: i64,
}

pub(crate) async fn head(store: &StoreHandle, scope: &ScopeId) -> Result<Option<Head>, Error> {
    let sql = "SELECT epoch, seq FROM coordination_head WHERE scope_id = ?1";
    let rows = store
        .query_consistent(sql, vec![Value::from(scope)])
        .await?;
    Ok(rows.into_iter().next())
}

/// Move the head on from the one that was read, or make it when none was.
///
/// Anything else that is there fails the whole transaction. A new head has a new
/// epoch, which no write from before an erasure has read.
pub(crate) fn stage_head(
    txn: &mut TxnBuilder,
    scope: &ScopeId,
    read: Option<&Head>,
) -> Result<(), Error> {
    stage_head_by(txn, scope, read, 1)
}

/// The same for a write of `events` events.
pub(crate) fn stage_head_by(
    txn: &mut TxnBuilder,
    scope: &ScopeId,
    read: Option<&Head>,
    events: i64,
) -> Result<(), Error> {
    let Some(read) = read else {
        let epoch = uuid::Uuid::now_v7().to_string();
        txn.push(Statement::with_params(
            "INSERT INTO coordination_head (scope_id, epoch, seq) VALUES (?1, ?2, ?3)",
            vec![
                Value::from(scope),
                Value::from(epoch),
                Value::Integer(events),
            ],
        ));
        return Ok(());
    };
    // Without the head that was read, this inserts a row without an epoch. The
    // column refuses it, and with it the whole transaction.
    txn.push(Statement::with_params(
        "INSERT INTO coordination_head (scope_id, epoch, seq)
         SELECT ?1, NULL, 0 WHERE NOT EXISTS (SELECT 1 FROM coordination_head
             WHERE scope_id = ?1 AND epoch = ?2 AND seq = ?3)",
        vec![
            Value::from(scope),
            Value::from(read.epoch.as_str()),
            Value::Integer(read.seq),
        ],
    ));
    txn.push(Statement::with_params(
        "UPDATE coordination_head SET seq = ?2 WHERE scope_id = ?1",
        vec![
            Value::from(scope),
            Value::Integer(read.seq.checked_add(events).ok_or_else(broken)?),
        ],
    ));
    Ok(())
}

/// One grant of the sender.
#[derive(Debug, Deserialize)]
pub(crate) struct Grant {
    role: String,
    repository: String,
    may_cancel: i64,
}

impl Grant {
    pub(crate) fn is(&self, role: CoordinationRole) -> bool {
        self.role == role.label()
    }
}

/// What a sender recorded before under the same source and id.
pub(crate) enum Earlier {
    Nothing,
    /// The same bytes, as a step.
    Step(Receipt),
    /// The same bytes, as a report, which moved nothing.
    Report {
        seq: u64,
        recorded: UnixSeconds,
    },
    /// Other bytes, or bytes that were erased.
    Other,
}

enum Ruling {
    Commit(Box<Prepared>),
    Repeat(Receipt),
}

/// One submission being decided.
pub(crate) struct Desk<'a> {
    pub(crate) store: &'a StoreHandle,
    pub(crate) scope: &'a ScopeId,
    pub(crate) owner: &'a Sub,
    pub(crate) head: &'a Head,
    pub(crate) sender: &'a Sender,
    pub(crate) now: UnixSeconds,
}

impl Desk<'_> {
    async fn decide(&self, sent: Submission<'_>) -> Result<Result<Ruling, Denial>, Error> {
        let grants = self.grants().await?;
        if grants.is_empty() && !self.owns_scope() {
            return Ok(Err(Denial::NoGrant));
        }
        // Before a repeat is looked for, which needs the bytes that are gone.
        if self.erased(sent.event).await? {
            return Ok(Err(Denial::Erased));
        }
        // Before the version is compared: a sender that lost the answer sends the
        // same again, and is told what happened and not that it is late.
        match self.earlier(sent.occurrence()).await? {
            Earlier::Step(receipt) => return Ok(Ok(Ruling::Repeat(receipt))),
            Earlier::Report { .. } | Earlier::Other => {
                return Ok(Err(Denial::IdentityConflict));
            }
            Earlier::Nothing => {}
        }
        let parts = sent.event.payload().parts();
        let request = match self.checked(parts, sent) {
            Ok(request) => request,
            Err(denial) => return Ok(Err(denial)),
        };
        match sent.asked {
            Asked::Create(content) => self.create(sent, request, content, &grants).await,
            Asked::Act(action) => self.act(sent, request, action, &grants).await,
        }
    }

    /// What needs no table: that the parts agree, and that the gate lets the texts
    /// through.
    fn checked<'e>(
        &self,
        parts: &'e CoordinationParts,
        sent: Submission<'_>,
    ) -> Result<&'e RequestRef, Denial> {
        let content = match sent.asked {
            Asked::Create(content) | Asked::Act(Action::Revise(content)) => Some(&**content),
            Asked::Act(_) => None,
        };
        let other_recipients = content.is_some_and(|content| {
            !parts.recipients.is_empty() && parts.recipients != content.parts().recipients
        });
        for (field, wrong) in [
            ("kind", parts.kind != kind_of(sent.asked)),
            ("recipients", other_recipients),
        ] {
            if wrong {
                return Err(Denial::Contradiction { field });
            }
        }
        // The bytes should hold this. Nothing makes them, so it is read too.
        let said = match sent.asked {
            Asked::Act(Action::Resolve(found)) => serde_json::to_value(found),
            _ => serde_json::to_value(content),
        };
        let said = said.map_err(|_| Denial::Contradiction { field: "original" })?;
        self.admitted(sent.occurrence(), Some(said))?;
        parts
            .request
            .as_ref()
            .ok_or(Denial::Contradiction { field: "request" })
    }

    /// Whether an occurrence is the sender's, in this scope, of a size that is kept,
    /// and says nothing that the gate holds back. `said` is what came beside it.
    pub(crate) fn admitted(
        &self,
        sent: Occurrence<'_>,
        said: Option<serde_json::Value>,
    ) -> Result<(), Denial> {
        let parts = sent.event.payload().parts();
        for (field, wrong) in [
            ("scope", parts.scope.as_str() != self.scope.as_str()),
            (
                "actor",
                parts.actor.as_str() != self.sender.subject.as_str(),
            ),
        ] {
            if wrong {
                return Err(Denial::Contradiction { field });
            }
        }
        if sent.original.len() > MAX_ORIGINAL_BYTES {
            return Err(Denial::Limit {
                what: "bytes in a submission",
                most: MAX_ORIGINAL_BYTES as u64,
            });
        }
        let unread = |_| Denial::Contradiction { field: "original" };
        let original = serde_json::from_slice(sent.original).map_err(unread)?;
        let event = serde_json::to_value(sent.event).map_err(unread)?;
        let texts = [Some(original), said, Some(event)];
        held_back(texts.iter().flatten())
            .map_or(Ok(()), |detector| Err(Denial::Withheld { detector }))
    }

    async fn create(
        &self,
        sent: Submission<'_>,
        request: &RequestRef,
        content: &RequestContent,
        grants: &[Grant],
    ) -> Result<Result<Ruling, Denial>, Error> {
        if request.revision != NonZeroU32::MIN {
            return Ok(Err(Denial::Contradiction {
                field: "request.revision",
            }));
        }
        if content.parts().owner.as_str() != self.sender.subject.as_str() {
            return Ok(Err(Denial::Contradiction { field: "owner" }));
        }
        let caller = self.caller(
            grants,
            content,
            grants.iter().any(|grant| grant.is(CoordinationRole::Owner)),
        );
        let next = match RequestState::create(request.id.clone(), content.clone(), &caller) {
            Ok(next) => next,
            Err(refusal) => return Ok(Err(refusal.into())),
        };
        if self.request(&request.id, None).await?.is_some() {
            return Ok(Err(Denial::RequestExists));
        }
        #[derive(Deserialize)]
        struct Count {
            count: i64,
        }
        let open: Vec<Count> = self
            .rows(
                "SELECT COUNT(*) AS count FROM coordination_request WHERE scope_id = ?1
                 AND work IN ('open', 'accepted', 'blocked', 'reported')",
                vec![],
            )
            .await?;
        if open
            .first()
            .is_some_and(|open| open.count >= i64::from(MAX_OPEN_REQUESTS))
        {
            return Ok(Err(Denial::Limit {
                what: "requests that are not closed",
                most: u64::from(MAX_OPEN_REQUESTS),
            }));
        }
        if let Some(before) = &content.parts().follows {
            // Its state alone: what it said may be erased.
            #[derive(Deserialize)]
            struct Work {
                work: String,
            }
            let of = vec![
                Value::from(before.id.as_str()),
                Value::from(before.revision.get()),
            ];
            let sql = "SELECT work FROM coordination_request
                 WHERE scope_id = ?1 AND request_id = ?2 AND revision = ?3";
            let rows: Vec<Work> = self.rows(sql, of).await?;
            let work = rows.first().map(|row| row.work.parse::<WorkState>());
            let closed = work.transpose().map_err(|_| broken())?;
            if !closed.is_some_and(WorkState::is_terminal) {
                return Ok(Err(Denial::Contradiction { field: "follows" }));
            }
        }
        let unknown = match self.addressed(&request.id, content).await? {
            Ok(unknown) => unknown,
            Err(denial) => return Ok(Err(denial)),
        };
        let mut out = self.recorded(sent.occurrence(), Some(&next))?;
        self.stage_created(&mut out, sent, &next)?;
        Ok(Ok(self.ready(out, unknown, &next)))
    }

    async fn act(
        &self,
        sent: Submission<'_>,
        request: &RequestRef,
        action: &Action,
        grants: &[Grant],
    ) -> Result<Result<Ruling, Denial>, Error> {
        // What an executor says of an older revision is about that one.
        let of = (*action == Action::Stopped).then_some(request.revision);
        let Some(state) = self.request(&request.id, of).await? else {
            return Ok(Err(Denial::UnknownRequest));
        };
        let expected = Expected {
            revision: request.revision,
            version: match (sent.event.payload().parts().expected_version, action) {
                (Some(version), _) => version,
                // These do not compare it.
                (None, Action::Acknowledge { .. } | Action::Decline { .. } | Action::Stopped) => {
                    state.current().version
                }
                (None, _) => {
                    return Ok(Err(Denial::Contradiction {
                        field: "expectedVersion",
                    }));
                }
            },
        };
        // Whoever created it, while it holds the owner's grant (D-26). A request
        // names its creator as its owner, and no revision changes that.
        let owner = state.content().parts().owner.as_str() == self.sender.subject.as_str()
            && grants.iter().any(|grant| grant.is(CoordinationRole::Owner));
        let caller = self.caller(grants, state.content(), owner);
        let Transition { next, superseded } = match state.apply(&caller, expected, action.clone()) {
            Ok(transition) => transition,
            Err(refusal) => return Ok(Err(refusal.into())),
        };
        let mut unknown = BTreeSet::new();
        if superseded.is_some() {
            unknown = match self.addressed(&request.id, next.content()).await? {
                Ok(unknown) => unknown,
                Err(denial) => return Ok(Err(denial)),
            };
        }
        let mut out = self.recorded(sent.occurrence(), Some(&next))?;
        if let Some(before) = superseded {
            self.stage_superseded(&mut out, &before);
            self.stage_created(&mut out, sent, &next)?;
        } else {
            self.stage_moved(&mut out, &state, &next)?;
        }
        Ok(Ok(self.ready(out, unknown, &next)))
    }

    /// Whether each recipient is somebody here, and what the request would wait
    /// for that nobody knows.
    async fn addressed(
        &self,
        id: &RequestId,
        content: &RequestContent,
    ) -> Result<Result<BTreeSet<RequestRef>, Denial>, Error> {
        #[derive(Deserialize)]
        struct Named {
            repository: String,
        }
        let named: Vec<Named> = self
            .rows(
                "SELECT DISTINCT repository FROM coordination_grant
                 WHERE scope_id = ?1 AND role = 'recipient'",
                vec![],
            )
            .await?;
        for (recipient, one) in content.parts().recipients.iter().enumerate() {
            let here = one.scope.is_none()
                && one
                    .role
                    .is_none_or(|role| role == CoordinationRole::Recipient);
            let repository = one.repository.as_deref().unwrap_or_default();
            if !here || !named.iter().any(|named| named.repository == repository) {
                return Ok(Err(Denial::NoSuchRecipient { recipient }));
            }
        }
        let waits_for = &content.parts().dependencies;
        let known = self.waiting(waits_for).await?;
        Ok(dependencies_without_cycle(id, waits_for, &known).map_err(Denial::Rule))
    }

    /// What each request that can be reached from `from` waits for now.
    async fn waiting(
        &self,
        from: &[RequestRef],
    ) -> Result<BTreeMap<RequestId, Vec<RequestRef>>, Error> {
        #[derive(Deserialize)]
        struct Edge {
            id: String,
            on_request: Option<String>,
            on_revision: Option<i64>,
        }
        let ids: Vec<&str> = from.iter().map(|one| one.id.as_str()).collect();
        let edges: Vec<Edge> = self
            .rows(
                "WITH RECURSIVE reached (id) AS (
                     SELECT value FROM json_each(?2)
                     UNION
                     SELECT d.on_request FROM reached r JOIN coordination_dependency d
                         ON d.scope_id = ?1 AND d.request_id = r.id)
                 SELECT r.id AS id, d.on_request, d.on_revision FROM reached r
                 LEFT JOIN coordination_dependency d
                     ON d.scope_id = ?1 AND d.request_id = r.id
                 WHERE EXISTS (SELECT 1 FROM coordination_request q
                     WHERE q.scope_id = ?1 AND q.request_id = r.id)",
                vec![Value::from(json(&ids)?)],
            )
            .await?;
        let mut known: BTreeMap<RequestId, Vec<RequestRef>> = BTreeMap::new();
        for edge in edges {
            let waits = known.entry(read_id(edge.id)?).or_default();
            if let (Some(id), Some(revision)) = (edge.on_request, edge.on_revision) {
                waits.push(RequestRef {
                    id: read_id(id)?,
                    revision: read_revision(revision)?,
                });
            }
        }
        Ok(known)
    }

    fn caller(&self, grants: &[Grant], content: &RequestContent, owner: bool) -> Caller {
        let recipient = |repository: &str| {
            grants.iter().any(|grant| {
                grant.is(CoordinationRole::Recipient) && grant.repository == repository
            })
        };
        Caller {
            subject: self.sender.subject.clone(),
            owner,
            resolver: grants
                .iter()
                .any(|grant| grant.is(CoordinationRole::Resolver)),
            may_cancel: self.owns_scope() || grants.iter().any(|grant| grant.may_cancel == 1),
            recipients: content
                .parts()
                .recipients
                .iter()
                .enumerate()
                .filter(|(_, one)| recipient(one.repository.as_deref().unwrap_or_default()))
                .map(|(at, _)| at)
                .collect(),
            presence: self.sender.presence,
        }
    }

    /// The owner of the scope, there as a person. It may cancel any request (D-26)
    /// and needs a grant for everything else.
    pub(crate) fn owns_scope(&self) -> bool {
        self.sender.presence == Presence::Person && self.sender.subject == *self.owner
    }

    /// The grants of the sender. One that names a client is for that client alone.
    pub(crate) async fn grants(&self) -> Result<Vec<Grant>, Error> {
        self.rows(
            "SELECT role, repository, may_cancel FROM coordination_grant
             WHERE scope_id = ?1 AND subject = ?2 AND client IN ('', ?3)",
            vec![
                Value::from(self.sender.subject.as_str()),
                Value::from(self.client()),
            ],
        )
        .await
    }

    /// Whether what the request of this event says was erased.
    pub(crate) async fn erased(&self, event: &CoordinationEvent) -> Result<bool, Error> {
        let Some(request) = &event.payload().parts().request else {
            return Ok(false);
        };
        let rows: Vec<serde::de::IgnoredAny> = self
            .rows(
                "SELECT 1 FROM coordination_request
                 WHERE scope_id = ?1 AND request_id = ?2 AND erased IS NOT NULL
                 UNION ALL SELECT 1 FROM coordination_event
                 WHERE scope_id = ?1 AND request_id = ?2 AND kind = 'content-erased' LIMIT 1",
                vec![Value::from(request.id.as_str())],
            )
            .await?;
        Ok(!rows.is_empty())
    }

    pub(crate) async fn earlier(&self, sent: Occurrence<'_>) -> Result<Earlier, Error> {
        #[derive(Deserialize)]
        struct Row {
            seq: i64,
            request_id: Option<String>,
            revision: Option<i64>,
            version: Option<i64>,
            work: Option<String>,
            recorded: i64,
            same: i64,
        }
        let identity = sent.event.identity();
        let rows: Vec<Row> = self
            .rows(
                "SELECT e.seq, e.request_id, e.revision, e.version, e.work, e.recorded,
                     COALESCE(o.bytes = ?6, 0) AS same
                 FROM coordination_event e LEFT JOIN coordination_object o
                     ON o.scope_id = e.scope_id AND o.object_id = e.original
                 WHERE e.scope_id = ?1 AND e.subject = ?2 AND e.client = ?3
                     AND e.source = ?4 AND e.event_id = ?5",
                vec![
                    Value::from(self.sender.subject.as_str()),
                    Value::from(self.client()),
                    Value::from(identity.source.as_str()),
                    Value::from(identity.id.as_str()),
                    Value::from(sent.original),
                ],
            )
            .await?;
        let Some(row) = rows.into_iter().next() else {
            return Ok(Earlier::Nothing);
        };
        if row.same != 1 {
            return Ok(Earlier::Other);
        }
        let (seq, recorded) = (read_count(row.seq)?, read_count(row.recorded)?);
        let recorded = UnixSeconds::new(recorded);
        let (Some(id), Some(revision), Some(version), Some(work)) =
            (row.request_id, row.revision, row.version, row.work)
        else {
            return Ok(Earlier::Report { seq, recorded });
        };
        Ok(Earlier::Step(Receipt {
            seq,
            request: RequestRef {
                id: read_id(id)?,
                revision: read_revision(revision)?,
            },
            version: read_count(version)?,
            work: work.parse().map_err(|_| broken())?,
            recorded,
        }))
    }

    /// One revision of a request, or the current one.
    async fn request(
        &self,
        id: &RequestId,
        revision: Option<NonZeroU32>,
    ) -> Result<Option<RequestState>, Error> {
        #[derive(Deserialize)]
        struct Row {
            revision: i64,
            version: i64,
            work: String,
            assignee: Option<i64>,
            assignee_subject: Option<String>,
            resolved_by: Option<String>,
            stopped: i64,
            content: String,
            resolution: Option<String>,
        }
        #[derive(Deserialize)]
        struct Delivery {
            state: String,
        }
        let rows: Vec<Row> = self
            .rows(
                "SELECT r.revision, r.version, r.work, r.assignee,
                     r.assignee_subject, r.resolved_by, r.stopped,
                     CAST(c.bytes AS TEXT) AS content, CAST(f.bytes AS TEXT) AS resolution
                 FROM coordination_request r
                 JOIN coordination_object c
                     ON c.scope_id = r.scope_id AND c.object_id = r.content
                 LEFT JOIN coordination_object f
                     ON f.scope_id = r.scope_id AND f.object_id = r.resolution
                 WHERE r.scope_id = ?1 AND r.request_id = ?2 AND (?3 IS NULL OR r.revision = ?3)
                 ORDER BY r.revision DESC LIMIT 1",
                vec![
                    Value::from(id.as_str()),
                    revision.map_or(Value::Null, |one| Value::from(one.get())),
                ],
            )
            .await?;
        let Some(row) = rows.into_iter().next() else {
            return Ok(None);
        };
        let deliveries: Vec<Delivery> = self
            .rows(
                "SELECT state FROM coordination_delivery
                 WHERE scope_id = ?1 AND request_id = ?2 AND revision = ?3 ORDER BY recipient",
                vec![Value::from(id.as_str()), Value::Integer(row.revision)],
            )
            .await?;
        let assignee = match (row.assignee, row.assignee_subject) {
            (Some(at), Some(subject)) => Some(Assignee {
                recipient: usize::try_from(at).map_err(|_| broken())?,
                subject: Sub::new(subject),
            }),
            _ => None,
        };
        let resolution = match (row.resolved_by, row.resolution) {
            (Some(by), Some(found)) => Some((Sub::new(by), read_json::<Disposition>(&found)?)),
            _ => None,
        };
        let stored = Stored {
            id: id.clone(),
            at: Expected {
                revision: read_revision(row.revision)?,
                version: read_count(row.version)?,
            },
            content: read_json(&row.content)?,
            work: row.work.parse().map_err(|_| broken())?,
            delivery: deliveries
                .into_iter()
                .map(|one| one.state.parse::<DeliveryState>().map_err(|_| broken()))
                .collect::<Result<_, _>>()?,
            assignee,
            resolution,
            stopped: row.stopped == 1,
        };
        RequestState::restore(stored).map(Some).ok_or_else(broken)
    }

    /// Run a query of this scope, which is always its first parameter.
    pub(crate) async fn rows<T: DeserializeOwned>(
        &self,
        sql: impl Into<std::borrow::Cow<'static, str>>,
        with: Vec<Value>,
    ) -> Result<Vec<T>, Error> {
        let mut values = vec![Value::from(self.scope)];
        values.extend(with);
        ask(self.store, sql, values).await
    }

    pub(crate) fn client(&self) -> &str {
        self.sender.client.as_deref().unwrap_or_default()
    }

    /// Start a transaction with the guard on the head and the event: a step and where
    /// it led, or a report, which leads nowhere.
    pub(crate) fn recorded(
        &self,
        sent: Occurrence<'_>,
        step: Option<&RequestState>,
    ) -> Result<TxnBuilder, Error> {
        let mut txn = TxnBuilder::new();
        stage_head(&mut txn, self.scope, Some(self.head))?;
        let original = self.object(&mut txn, "original", sent.original.to_vec());
        let parts = sent.event.payload().parts();
        let identity = sent.event.identity();
        let request = step
            .map(RequestState::reference)
            .or_else(|| parts.request.clone());
        let (id, revision) = request.map(|one| (one.id, one.revision)).unzip();
        self.stage(
            &mut txn,
            "INSERT INTO coordination_event (scope_id, seq, subject, client, source, event_id,
                 kind, conversation, request_id, revision, version, work, run, original, recorded)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
            vec![
                Value::Integer(self.seq()?),
                Value::from(self.sender.subject.as_str()),
                Value::from(self.client()),
                Value::from(identity.source.as_str()),
                Value::from(identity.id.as_str()),
                Value::from(parts.kind.label()),
                Value::from(parts.conversation.as_str()),
                Value::from(id.map(|id| id.as_str().to_owned())),
                revision.map_or(Value::Null, |one| Value::from(one.get())),
                match step {
                    Some(next) => Value::Integer(count(next.current().version)?),
                    None => Value::Null,
                },
                step.map_or(Value::Null, |next| Value::from(next.work().label())),
                Value::from(parts.run.as_ref().map(|run| run.as_str().to_owned())),
                Value::from(original),
                Value::Integer(seconds_to_sql(self.now)),
            ],
        );
        // Names nothing that somebody wrote: a consumer reads the scope.
        Outbox::stage(
            &mut txn,
            &Envelope::new(
                WAKEUP_KIND,
                Some(self.owner.as_str().to_owned()),
                self.scope.as_str(),
                Revision::new(u64::try_from(self.seq()?).map_err(|_| broken())?),
            ),
        );
        Ok(txn)
    }

    fn stage_created(
        &self,
        txn: &mut TxnBuilder,
        sent: Submission<'_>,
        next: &RequestState,
    ) -> Result<(), Error> {
        let RequestRef { id, revision } = next.reference();
        let content = self.object(txn, "content", json(next.content())?.into_bytes());
        let at = Value::Integer(seconds_to_sql(self.now));
        self.stage(
            txn,
            "INSERT INTO coordination_request (scope_id, request_id, revision, version,
                 conversation, created_by, work, stopped, content, created, changed)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8, ?9, ?9)",
            vec![
                Value::from(id.as_str()),
                Value::from(revision.get()),
                Value::Integer(count(next.current().version)?),
                Value::from(sent.event.payload().parts().conversation.as_str()),
                Value::from(self.sender.subject.as_str()),
                Value::from(next.work().label()),
                Value::from(content),
                at.clone(),
            ],
        );
        let recipients = &next.content().parts().recipients;
        for (at_recipient, (one, state)) in recipients.iter().zip(next.delivery()).enumerate() {
            self.stage(
                txn,
                "INSERT INTO coordination_delivery (scope_id, request_id, revision, recipient,
                     repository, state, changed, due) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7 + ?8)",
                vec![
                    Value::from(id.as_str()),
                    Value::from(revision.get()),
                    Value::Integer(index(at_recipient)?),
                    Value::from(one.repository.as_deref().unwrap_or_default()),
                    Value::from(state.label()),
                    at.clone(),
                    Value::Integer(count(FIRST_WAIT)?),
                ],
            );
        }
        for on in &next.content().parts().dependencies {
            self.stage(
                txn,
                "INSERT INTO coordination_dependency (scope_id, request_id, revision,
                     on_request, on_revision) VALUES (?1, ?2, ?3, ?4, ?5)",
                vec![
                    Value::from(id.as_str()),
                    Value::from(revision.get()),
                    Value::from(on.id.as_str()),
                    Value::from(on.revision.get()),
                ],
            );
        }
        Ok(())
    }

    /// Close the revision that another one replaces. What it asked for stays in its
    /// content; what the request waits for is the new revision's to say.
    fn stage_superseded(&self, txn: &mut TxnBuilder, before: &RequestState) {
        let RequestRef { id, revision } = before.reference();
        self.stage(
            txn,
            "UPDATE coordination_request SET work = ?4, changed = ?5
             WHERE scope_id = ?1 AND request_id = ?2 AND revision = ?3",
            vec![
                Value::from(id.as_str()),
                Value::from(revision.get()),
                Value::from(before.work().label()),
                Value::Integer(seconds_to_sql(self.now)),
            ],
        );
        self.stage(
            txn,
            "DELETE FROM coordination_dependency WHERE scope_id = ?1 AND request_id = ?2",
            vec![Value::from(id.as_str())],
        );
    }

    /// Write what one step changed in a revision that stays.
    fn stage_moved(
        &self,
        txn: &mut TxnBuilder,
        before: &RequestState,
        next: &RequestState,
    ) -> Result<(), Error> {
        let RequestRef { id, revision } = next.reference();
        let at = Value::Integer(seconds_to_sql(self.now));
        let resolution = match next.resolution() {
            Some((by, found)) if before.resolution().is_none() => {
                let object = self.object(txn, "resolution", json(found)?.into_bytes());
                Some((by.as_str().to_owned(), object))
            }
            _ => None,
        };
        let (resolved_by, resolution) = resolution.unzip();
        let assignee = next.assignee();
        self.stage(
            txn,
            "UPDATE coordination_request SET version = ?4, work = ?5, assignee = ?6,
                 assignee_subject = ?7, stopped = ?8, changed = ?9,
                 resolved_by = COALESCE(?10, resolved_by), resolution = COALESCE(?11, resolution)
             WHERE scope_id = ?1 AND request_id = ?2 AND revision = ?3",
            vec![
                Value::from(id.as_str()),
                Value::from(revision.get()),
                Value::Integer(count(next.current().version)?),
                Value::from(next.work().label()),
                match assignee {
                    Some(by) => Value::Integer(index(by.recipient)?),
                    None => Value::Null,
                },
                Value::from(assignee.map(|by| by.subject.as_str().to_owned())),
                Value::from(next.executor_stopped()),
                at.clone(),
                Value::from(resolved_by),
                Value::from(resolution),
            ],
        );
        let changed = before.delivery().iter().zip(next.delivery()).enumerate();
        for (recipient, (_, state)) in changed.filter(|(_, (was, is))| was != is) {
            self.stage(
                txn,
                "UPDATE coordination_delivery SET state = ?5, changed = ?6
                 WHERE scope_id = ?1 AND request_id = ?2 AND revision = ?3 AND recipient = ?4",
                vec![
                    Value::from(id.as_str()),
                    Value::from(revision.get()),
                    Value::Integer(index(recipient)?),
                    Value::from(state.label()),
                    at.clone(),
                ],
            );
        }
        // A closed request waits for nothing. Its content still says what it did.
        if next.work().is_terminal() {
            self.stage(
                txn,
                "DELETE FROM coordination_dependency
                 WHERE scope_id = ?1 AND request_id = ?2 AND revision = ?3",
                vec![Value::from(id.as_str()), Value::from(revision.get())],
            );
        }
        Ok(())
    }

    fn ready(&self, txn: TxnBuilder, unknown: BTreeSet<RequestRef>, next: &RequestState) -> Ruling {
        Ruling::Commit(Box::new(Prepared {
            scope: self.scope.clone(),
            head: self.head.clone(),
            receipt: Receipt {
                seq: self.head.seq.unsigned_abs().saturating_add(1),
                request: next.reference(),
                version: next.current().version,
                work: next.work(),
                recorded: self.now,
            },
            unknown,
            txn,
        }))
    }

    /// Stage bytes under a name of their own, and return the name.
    fn object(&self, txn: &mut TxnBuilder, kind: &'static str, bytes: Vec<u8>) -> String {
        let id = uuid::Uuid::now_v7().to_string();
        self.stage(
            txn,
            "INSERT INTO coordination_object (scope_id, object_id, kind, bytes, algorithm, digest)
             VALUES (?1, ?2, ?3, ?4, 'sha256', ?5)",
            vec![
                Value::from(id.as_str()),
                Value::from(kind),
                Value::from(bytes.as_slice()),
                Value::from(hex_digest(&bytes)),
            ],
        );
        id
    }

    /// Stage a statement of this scope, which is always its first parameter.
    fn stage(&self, txn: &mut TxnBuilder, sql: &'static str, with: Vec<Value>) {
        let mut values = vec![Value::from(self.scope)];
        values.extend(with);
        txn.push(Statement::with_params(sql, values));
    }

    pub(crate) fn seq(&self) -> Result<i64, Error> {
        self.head.seq.checked_add(1).ok_or_else(broken)
    }
}

const fn kind_of(asked: &Asked) -> CoordinationKind {
    match asked {
        Asked::Create(_) => CoordinationKind::RequestCreated,
        Asked::Act(action) => match action {
            Action::Acknowledge { .. } => CoordinationKind::DeliveryAcknowledged,
            Action::Decline { .. } => CoordinationKind::DeliveryDeclined,
            Action::Accept { .. } => CoordinationKind::WorkAccepted,
            Action::Block => CoordinationKind::WorkBlocked,
            Action::Report => CoordinationKind::WorkReported,
            Action::Resolve(_) => CoordinationKind::RequestResolved,
            Action::Cancel => CoordinationKind::RequestCancelled,
            Action::Stopped => CoordinationKind::ExecutorStopped,
            Action::Revise(_) => CoordinationKind::RequestRevised,
        },
    }
}

/// The detector that holds back a text anywhere in `values`.
pub(crate) fn held_back<'v>(
    values: impl IntoIterator<Item = &'v serde_json::Value>,
) -> Option<String> {
    let rules = SecretRules::default();
    let mut values = values.into_iter();
    values.find_map(|value| withheld(value, &rules))
}

/// The detector that holds back a text anywhere in `value`, names included.
fn withheld(value: &serde_json::Value, rules: &SecretRules) -> Option<String> {
    let scan = |text: &str| {
        secrets::scan(&normalize::text(text), rules).map(|found| found.detector.to_string())
    };
    match value {
        serde_json::Value::String(text) => scan(text),
        serde_json::Value::Array(all) => all.iter().find_map(|one| withheld(one, rules)),
        serde_json::Value::Object(all) => all
            .iter()
            .find_map(|(name, one)| scan(name).or_else(|| withheld(one, rules))),
        _ => None,
    }
}

fn json<T: serde::Serialize + ?Sized>(value: &T) -> Result<String, Error> {
    serde_json::to_string(value)
        .map_err(|_| Error::Validation("a coordination record does not serialize".to_owned()))
}

pub(crate) fn read_json<T: DeserializeOwned>(text: &str) -> Result<T, Error> {
    serde_json::from_str(text).map_err(|_| broken())
}

fn read_id(id: String) -> Result<RequestId, Error> {
    RequestId::new(id).map_err(|_| broken())
}

fn read_revision(revision: i64) -> Result<NonZeroU32, Error> {
    u32::try_from(revision)
        .ok()
        .and_then(NonZeroU32::new)
        .ok_or_else(broken)
}

pub(crate) fn read_count(count: i64) -> Result<u64, Error> {
    u64::try_from(count).map_err(|_| broken())
}

pub(crate) fn count(value: u64) -> Result<i64, Error> {
    i64::try_from(value).map_err(|_| broken())
}

pub(crate) fn index(at: usize) -> Result<i64, Error> {
    i64::try_from(at).map_err(|_| broken())
}

pub(crate) fn broken() -> Error {
    Error::Integrity("a coordination record does not read back".to_owned())
}
