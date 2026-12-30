//! Room for new reports (spec 045 B-11, D-50): the bytes of old ones go, and the line of
//! each stays.
//!
//! What a report found is in rows of its own and stays as it is, but what its evidence
//! pointed to was only in the bytes. The event stays, so the same report is not taken for
//! a new one, and no reader has to start over.

use aicortex_types::Scope;
use rahi_ledger::{Decision, DecisionId, DecisionKind, Outcome};
use rahi_store::{Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, UnixSeconds};
use serde::Deserialize;

use crate::coordination_grants::allowed;
use crate::coordination_read::NOT_CLOSED;
use crate::coordination_repo::{
    Denial, MAX_ATTEMPTS, Sender, broken, head, lease_key, project, stage_head_by,
};
use crate::scope_repo::seconds_to_sql;
use crate::{CoordinationReports, DecisionOutbox, ReasonCode, ScopeId};

/// The most reports whose bytes one call removes.
pub const MAX_REMOVED: u32 = 1_000;

/// What came of asking for room.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Room {
    /// It was made, unless there was nothing to remove.
    Made {
        /// How many reports lost their bytes.
        removed: u64,
        /// Whether there are more from before that time.
        more: bool,
    },
    /// Nothing was written.
    Refused(Denial),
}

impl CoordinationReports {
    /// Remove the bytes of the oldest reports that were recorded before a time, at most
    /// [`MAX_REMOVED`]. Only the owner of the scope may, as a person.
    ///
    /// These keep theirs: a settlement, whose reason the schema would remove with them; a
    /// report about a request that is not closed; and one whose finding stands in a
    /// conflict that is open. A call that removes anything records one Decision, with the
    /// time and the count.
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] for a scope that is not a project, and the store's error.
    /// After an error it is not known whether the bytes are gone.
    pub async fn make_room(
        store: &StoreHandle,
        scope: &Scope,
        by: &Sender,
        before: UnixSeconds,
        now: UnixSeconds,
    ) -> Result<Room, Error> {
        project(scope)?;
        if let Err(denial) = allowed(scope, by) {
            return Ok(Room::Refused(denial));
        }
        let lease = store.lease(&lease_key(scope)).await?;
        let done = remove(store, scope, by, before, now).await;
        lease.release().await;
        done
    }
}

#[derive(PartialEq, Deserialize)]
struct Row {
    original: String,
}

async fn remove(
    store: &StoreHandle,
    scope: &Scope,
    by: &Sender,
    before: UnixSeconds,
    now: UnixSeconds,
) -> Result<Room, Error> {
    let id = ScopeId::of(scope);
    let sql = format!(
        "SELECT e.original FROM coordination_event e
         JOIN coordination_object o ON o.scope_id = e.scope_id AND o.object_id = e.original
         WHERE e.scope_id = ?1 AND e.version IS NULL AND e.archived = 0
             AND e.kind <> 'content-erased' AND e.recorded < ?2
             AND NOT EXISTS (SELECT 1 FROM coordination_settlement s
                 WHERE s.scope_id = ?1 AND s.seq = e.seq)
             AND NOT EXISTS (SELECT 1 FROM coordination_request r
                 WHERE r.scope_id = ?1 AND r.request_id = e.request_id AND r.work IN {NOT_CLOSED})
             AND NOT EXISTS (SELECT 1 FROM coordination_finding f JOIN coordination_finding g
                     ON g.scope_id = f.scope_id AND g.about = f.about AND g.stands = 1
                         AND (g.seq, g.place) <> (f.seq, f.place)
                 WHERE f.scope_id = ?1 AND f.seq = e.seq AND f.stands = 1)
         ORDER BY e.seq LIMIT ?3"
    );
    for _ in 0..MAX_ATTEMPTS {
        let Some(at) = head(store, &id).await? else {
            return Ok(Room::Made {
                removed: 0,
                more: false,
            });
        };
        // One more than is removed tells whether there are more.
        let with = vec![
            Value::from(&id),
            Value::Integer(seconds_to_sql(before)),
            Value::from(MAX_REMOVED.saturating_add(1)),
        ];
        let rows: Vec<Row> = store.query_consistent(sql.clone(), with.clone()).await?;
        let most = usize::try_from(MAX_REMOVED).unwrap_or(usize::MAX);
        let more = rows.len() > most;
        let gone: Vec<_> = rows.iter().take(most).map(|row| &row.original).collect();
        let removed = u64::try_from(gone.len()).map_err(|_| broken())?;
        if removed > 0 {
            let count = Value::Integer(i64::try_from(removed).map_err(|_| broken())?);
            let gone = Value::from(serde_json::to_string(&gone).map_err(|_| broken())?);
            let mut txn = TxnBuilder::new();
            // Nothing was reported, settled or asked since, or all of it fails.
            stage_head_by(&mut txn, &id, Some(&at), 0)?;
            // This moves no head, so another such call is seen by what is still there.
            txn.push(Statement::with_params(
                "INSERT INTO coordination_head (scope_id, epoch, seq)
                 SELECT ?1, NULL, 0 WHERE ?3 <> (SELECT COUNT(*) FROM coordination_object
                     WHERE scope_id = ?1 AND object_id IN (SELECT value FROM json_each(?2)))",
                vec![Value::from(&id), gone.clone(), count],
            ));
            for sql in [
                // A finding goes with the bytes that it names (D-40), so it lets go first.
                "UPDATE coordination_finding SET original = NULL WHERE scope_id = ?1
                     AND original IN (SELECT value FROM json_each(?2))",
                "DELETE FROM coordination_object WHERE scope_id = ?1
                     AND object_id IN (SELECT value FROM json_each(?2))",
            ] {
                let with = vec![Value::from(&id), gone.clone()];
                txn.push(Statement::with_params(sql, with));
            }
            let decision = decision(scope, by, before, removed);
            txn.push(DecisionOutbox::stage(scope, &decision, now)?);
            if let Err(error) = store.txn(txn.into_statements()).await {
                let still: Vec<Row> = store.query_consistent(sql.clone(), with).await?;
                if still == rows && head(store, &id).await?.as_ref() == Some(&at) {
                    return Err(error);
                }
                continue;
            }
        }
        return Ok(Room::Made { removed, more });
    }
    Ok(Room::Refused(Denial::Busy))
}

/// It names no report: an id is its sender's text, and no erasure reaches the chain.
fn decision(scope: &Scope, by: &Sender, before: UnixSeconds, removed: u64) -> Decision {
    let id = uuid::Uuid::now_v7().simple();
    Decision::new(
        DecisionId::new(format!("coordination.room-{id}")),
        DecisionKind::new("coordination.room"),
        by.subject.clone(),
        Outcome::Allow,
        "the bytes of old coordination reports were removed",
    )
    .with_payload(serde_json::json!({
        "scope": scope.to_string(),
        "reason_code": ReasonCode::CoordinationRoom.label(),
        "before": before.get(),
        "removed": removed,
    }))
}
