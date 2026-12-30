//! The erasure of what one request says (spec 045 B-11, D-30).
//!
//! Every text of a request is in `coordination_object`: what each of its revisions
//! asks for, what a resolver found, and the bytes that its events arrived in. They
//! go together with their digests, because a text is often carried from one
//! revision to the next. What stays names the request, says who did what and when,
//! and points at objects that are not there. An object's id is random and not made
//! from its bytes, so it says nothing of them.
//!
//! A request can be known here only from what was reported or imported of it. Then its
//! events lose their bytes in the same way, and the event that says so keeps the id from
//! coming back (D-45).

use aicortex_types::{RequestId, Scope, WorkState};
use rahi_ledger::{Decision, DecisionId, DecisionKind, Outcome};
use rahi_store::{Envelope, Outbox, Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, Revision, UnixSeconds};
use serde::Deserialize;

use crate::coordination_findings::stage_request_erasure;
use crate::coordination_grants::allowed;
use crate::coordination_repo::{
    Denial, Head, MAX_ATTEMPTS, Sender, WAKEUP_KIND, broken, head, lease_key, project, stage_head,
};
use crate::scope_repo::seconds_to_sql;
use crate::{DecisionOutbox, ReasonCode, ScopeId};

/// The source of the events that this store records by itself.
pub const OWN_SOURCE: &str = "urn:aicortex:coordination";

/// What came of an erasure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RequestErasure {
    /// The texts are gone.
    Erased {
        /// Whether the request was not closed, and is cancelled by this.
        cancelled: bool,
    },
    /// They were gone already. Nothing was written.
    Unchanged,
    /// Nothing was written.
    Refused(Denial),
}

/// Erases what requests say.
#[derive(Clone, Copy, Debug, Default)]
pub struct CoordinationEraser;

/// The request's newest revision.
#[derive(Deserialize)]
struct Newest {
    revision: i64,
    /// Where it stands, unless only events tell of it.
    version: Option<i64>,
    work: Option<String>,
    conversation: String,
    erased: Option<i64>,
}

impl CoordinationEraser {
    /// Remove every text of a request, and cancel it when it is not closed. Only the
    /// owner of the scope may, as a person (D-30).
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] for a scope that is not a project, and the store's
    /// error. After an error it is not known whether the texts are gone: asking
    /// again tells.
    pub async fn erase(
        store: &StoreHandle,
        scope: &Scope,
        by: &Sender,
        request: &RequestId,
        now: UnixSeconds,
    ) -> Result<RequestErasure, Error> {
        project(scope)?;
        if let Err(denial) = allowed(scope, by) {
            return Ok(RequestErasure::Refused(denial));
        }
        let lease = store.lease(&lease_key(scope)).await?;
        let done = Self::attempts(store, scope, by, request, now).await;
        lease.release().await;
        done
    }

    async fn attempts(
        store: &StoreHandle,
        scope: &Scope,
        by: &Sender,
        request: &RequestId,
        now: UnixSeconds,
    ) -> Result<RequestErasure, Error> {
        let id = ScopeId::of(scope);
        for _ in 0..MAX_ATTEMPTS {
            let before = head(store, &id).await?;
            let mut rows: Vec<Newest> = store
                .query_consistent(
                    "SELECT revision, version, work, conversation, erased
                     FROM coordination_request WHERE scope_id = ?1 AND request_id = ?2
                     ORDER BY revision DESC LIMIT 1",
                    vec![Value::from(&id), Value::from(request.as_str())],
                )
                .await?;
            if rows.is_empty() {
                let only_told = "SELECT MAX(revision) AS revision, NULL AS version, NULL AS work,
                         MIN(conversation) AS conversation,
                         MAX(CASE WHEN kind = 'content-erased' THEN recorded END) AS erased
                     FROM coordination_event WHERE scope_id = ?1 AND request_id = ?2
                     GROUP BY request_id";
                let of = vec![Value::from(&id), Value::from(request.as_str())];
                rows = store.query_consistent(only_told, of).await?;
            }
            let answer = match (&before, rows.first()) {
                (Some(_), Some(newest)) if newest.erased.is_none() => None,
                (Some(_), Some(_)) => Some(RequestErasure::Unchanged),
                _ => Some(RequestErasure::Refused(Denial::UnknownRequest)),
            };
            if let Some(answer) = answer {
                if head(store, &id).await? == before {
                    return Ok(answer);
                }
                continue;
            }
            let (Some(at), Some(newest)) = (&before, rows.first()) else {
                continue;
            };
            let work = newest.work.as_deref().map(str::parse::<WorkState>);
            let work = work.transpose().map_err(|_| broken())?;
            let cancelled = work.is_some_and(|work| !work.is_terminal());
            let mut txn = staged(scope, &id, at, by, request, newest, cancelled, now)?;
            stage_request_erasure(store, &mut txn, &id, request).await?;
            let Err(error) = store.txn(txn.into_statements()).await else {
                return Ok(RequestErasure::Erased { cancelled });
            };
            if head(store, &id).await? == before {
                return Err(error);
            }
        }
        Ok(RequestErasure::Refused(Denial::Busy))
    }
}

#[allow(clippy::too_many_arguments)]
fn staged(
    scope: &Scope,
    id: &ScopeId,
    before: &Head,
    by: &Sender,
    request: &RequestId,
    newest: &Newest,
    cancelled: bool,
    now: UnixSeconds,
) -> Result<TxnBuilder, Error> {
    let seq = before.seq.checked_add(1).ok_or_else(broken)?;
    let version = match newest.version {
        Some(version) => {
            let next = version.checked_add(i64::from(cancelled));
            Value::Integer(next.ok_or_else(broken)?)
        }
        None => Value::Null,
    };
    let work = if cancelled {
        Some(WorkState::Cancelled.label().to_owned())
    } else {
        newest.work.clone()
    };
    let at = Value::Integer(seconds_to_sql(now));
    let mut txn = TxnBuilder::new();
    stage_head(&mut txn, id, Some(before))?;
    let mut stage = |sql: &'static str, with: Vec<Value>| {
        let mut values = vec![Value::from(id), Value::from(request.as_str())];
        values.extend(with);
        txn.push(Statement::with_params(sql, values));
    };
    stage(
        "DELETE FROM coordination_object WHERE scope_id = ?1 AND object_id IN (
             SELECT content FROM coordination_request WHERE scope_id = ?1 AND request_id = ?2
             UNION ALL SELECT resolution FROM coordination_request
                 WHERE scope_id = ?1 AND request_id = ?2 AND resolution IS NOT NULL
             UNION ALL SELECT original FROM coordination_event
                 WHERE scope_id = ?1 AND request_id = ?2)",
        vec![],
    );
    stage(
        "UPDATE coordination_request SET erased = ?3 WHERE scope_id = ?1 AND request_id = ?2",
        vec![at.clone()],
    );
    stage(
        "UPDATE coordination_request SET version = ?4, work = ?5, changed = ?6
         WHERE scope_id = ?1 AND request_id = ?2 AND revision = ?3",
        vec![
            Value::Integer(newest.revision),
            version.clone(),
            Value::from(work.clone()),
            at.clone(),
        ],
    );
    // As for any request that closes.
    stage(
        "DELETE FROM coordination_dependency WHERE scope_id = ?1 AND request_id = ?2",
        vec![],
    );
    // It arrived in no bytes, so its original is an object that never was.
    stage(
        "INSERT INTO coordination_event (scope_id, request_id, seq, subject, client, source,
             event_id, kind, conversation, revision, version, work, original, recorded)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'content-erased', ?8, ?9, ?10, ?11, '', ?12)",
        vec![
            Value::Integer(seq),
            Value::from(by.subject.as_str()),
            Value::from(by.client.as_deref().unwrap_or_default()),
            Value::from(OWN_SOURCE),
            Value::from(uuid::Uuid::now_v7().to_string()),
            Value::from(newest.conversation.as_str()),
            Value::Integer(newest.revision),
            version,
            Value::from(work),
            at,
        ],
    );
    Outbox::stage(
        &mut txn,
        &Envelope::new(
            WAKEUP_KIND,
            Some(scope.owner.as_str().to_owned()),
            id.as_str(),
            Revision::new(u64::try_from(seq).map_err(|_| broken())?),
        ),
    );
    txn.push(DecisionOutbox::stage(
        scope,
        &decision(scope, by, cancelled),
        now,
    )?);
    Ok(txn)
}

/// The Decision does not name the request: its id is the sender's text, and no
/// erasure reaches the chain.
fn decision(scope: &Scope, by: &Sender, cancelled: bool) -> Decision {
    Decision::new(
        DecisionId::new(format!(
            "coordination.erase-{}",
            uuid::Uuid::now_v7().simple()
        )),
        DecisionKind::new("coordination.erase"),
        by.subject.clone(),
        Outcome::Allow,
        "the texts of one coordination request were erased",
    )
    .with_payload(serde_json::json!({
        "scope": scope.to_string(),
        "reason_code": ReasonCode::CoordinationErase.label(),
        "cancelled": cancelled,
    }))
}
