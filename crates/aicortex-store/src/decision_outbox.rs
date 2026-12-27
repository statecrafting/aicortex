//! Durable, validated Decisions committed with their acts (spec 024 B-7).

use aicortex_types::Scope;
use rahi_ledger::{Decision, Ledger};
use rahi_store::{Statement, StoreHandle, Value};
use rahi_types::{Error, UnixSeconds};
use serde::Deserialize;

use crate::scope_repo::seconds_to_sql;
use crate::{ReadStore, ScopeId, validate_decision};

/// The result of one bounded drain.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DrainReport {
    /// Successfully delivered Decisions, including already appended replays.
    pub appended: u64,
    /// Failed attempts scheduled for retry.
    pub retried: u64,
    /// Decisions that exhausted the retry budget or could not be decoded.
    pub dead: u64,
}

/// Deployment health, containing counts and age only.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
pub struct OutboxStatus {
    /// Decisions awaiting delivery.
    pub pending: i64,
    /// Decisions requiring operator attention.
    pub dead: i64,
    /// Age of the oldest pending Decision, or zero for an empty queue.
    pub oldest_pending_age_secs: i64,
}

#[derive(Deserialize)]
struct Pending {
    scope_id: String,
    decision_id: String,
    decision: String,
    attempts: u32,
}

/// The outbox key of a Decision about the deployment and not about a scope.
/// A [`ScopeId`] derived from a scope is a hex digest, so none collides with
/// it, and no scope erasure removes its rows.
const DEPLOYMENT_KEY: &str = "deployment";

/// The durable Decision delivery queue.
pub struct DecisionOutbox;

impl DecisionOutbox {
    /// Validate and stage a Decision in the transaction carrying its act.
    ///
    /// # Errors
    /// Invalid or mismatched scope, invalid payload, or serialization failure.
    pub fn stage(scope: &Scope, decision: &Decision, now: UnixSeconds) -> Result<Statement, Error> {
        Self::stage_if(scope, decision, now, "1", Vec::new())
    }

    /// As [`Self::stage`], but the Decision is kept only where `condition`
    /// holds when the statement runs, so a statement before it that changed
    /// nothing leaves none. Its parameters count on from `?5`.
    ///
    /// The condition becomes part of the SQL, so it is `'static`: text of this
    /// crate, never made from input. A value goes in `params`.
    pub(crate) fn stage_if(
        scope: &Scope,
        decision: &Decision,
        now: UnixSeconds,
        condition: &'static str,
        params: Vec<Value>,
    ) -> Result<Statement, Error> {
        validate_decision(decision)?;
        if decision
            .payload
            .as_value()
            .get("scope")
            .and_then(serde_json::Value::as_str)
            != Some(scope.to_string().as_str())
        {
            return Err(Error::Validation(
                "Decision scope does not match outbox scope".to_owned(),
            ));
        }
        let encoded = serde_json::to_string(decision)
            .map_err(|_| Error::Validation("Decision serialization failed".to_owned()))?;
        let mut values = vec![
            Value::from(&ScopeId::of(scope)),
            Value::from(decision.id.as_str()),
            Value::from(encoded),
            Value::Integer(seconds_to_sql(now)),
        ];
        values.extend(params);
        Ok(Statement::with_params(
            format!(
                "INSERT INTO decision_outbox
                 (scope_id, decision_id, decision, created, next_attempt, state)
                 SELECT ?1, ?2, ?3, ?4, ?4, 'pending' WHERE {condition}
                 ON CONFLICT (scope_id, decision_id) DO NOTHING"
            ),
            values,
        ))
    }

    /// Stage a committed erasure receipt as recorded, including legacy reason codes.
    /// The eraser supplies the durable receipt's scope and final journal totals.
    pub(crate) fn stage_receipt(
        scope: &ScopeId,
        decision: &Decision,
        now: UnixSeconds,
    ) -> Result<Statement, Error> {
        let encoded = serde_json::to_string(decision)
            .map_err(|_| Error::Validation("Decision serialization failed".to_owned()))?;
        Ok(Statement::with_params(
            "INSERT INTO decision_outbox
             (scope_id, decision_id, decision, created, next_attempt, state)
             VALUES (?1, ?2, ?3, ?4, ?4, 'pending')
             ON CONFLICT (scope_id, decision_id) DO NOTHING",
            vec![
                Value::from(scope),
                Value::from(decision.id.as_str()),
                Value::from(encoded),
                Value::Integer(seconds_to_sql(now)),
            ],
        ))
    }

    /// Stage a Decision that names no scope, such as a vocabulary
    /// registration. The caller builds it from non-content values only.
    pub(crate) fn stage_deployment(
        decision: &Decision,
        now: UnixSeconds,
    ) -> Result<Statement, Error> {
        Self::stage_receipt(&ScopeId::stored(DEPLOYMENT_KEY), decision, now)
    }

    /// As [`Self::stage_deployment`], but the Decision is kept only if the
    /// statement right before it in the transaction changed a row.
    pub(crate) fn stage_deployment_if_changed(
        decision: &Decision,
        now: UnixSeconds,
    ) -> Result<Statement, Error> {
        let encoded = serde_json::to_string(decision)
            .map_err(|_| Error::Validation("Decision serialization failed".to_owned()))?;
        Ok(Statement::with_params(
            "INSERT INTO decision_outbox
             (scope_id, decision_id, decision, created, next_attempt, state)
             SELECT ?1, ?2, ?3, ?4, ?4, 'pending' WHERE changes() = 1",
            vec![
                Value::from(DEPLOYMENT_KEY),
                Value::from(decision.id.as_str()),
                Value::from(encoded),
                Value::Integer(seconds_to_sql(now)),
            ],
        ))
    }

    /// Stage a dead row for a Decision that cannot be read back, so health
    /// counts it. `cause` is a fixed label, never content.
    pub(crate) fn stage_dead(
        scope: &ScopeId,
        decision_id: &str,
        encoded: &str,
        cause: &'static str,
        now: UnixSeconds,
    ) -> Statement {
        Statement::with_params(
            "INSERT INTO decision_outbox
             (scope_id, decision_id, decision, created, next_attempt, state, last_error)
             VALUES (?1, ?2, ?3, ?4, ?4, 'dead', ?5)
             ON CONFLICT (scope_id, decision_id) DO NOTHING",
            vec![
                Value::from(scope),
                Value::from(decision_id),
                Value::from(encoded),
                Value::Integer(seconds_to_sql(now)),
                Value::from(cause),
            ],
        )
    }

    /// Deliver at most 100 due Decisions and prune at most 500 old deliveries.
    ///
    /// First moves at most as many committed, undelivered erasure receipts
    /// into the queue; a damaged one is queued as dead and counted there.
    ///
    /// The deployment worker selects scope ids with each row; every mutation
    /// uses that scope and Decision id. Updates compare attempts so overlapping
    /// workers cannot double-count one failure or overwrite a successful append.
    /// A crash after append is safe because the chassis owns append idempotency.
    ///
    /// # Errors
    /// Store failures. Ledger failures are retried; undecodable rows are marked dead.
    pub async fn drain(
        store: &StoreHandle,
        ledger: &Ledger,
        now: UnixSeconds,
        limit: u32,
    ) -> Result<DrainReport, Error> {
        let at = seconds_to_sql(now);
        let damaged = crate::erasure::hand_off_ready(store, now, limit.min(100)).await?;
        let rows: Vec<Pending> = store
            .query_consistent(
                "SELECT scope_id, decision_id, decision, attempts FROM decision_outbox
             WHERE state = 'pending' AND next_attempt <= ?1
             ORDER BY created, scope_id, decision_id LIMIT ?2",
                vec![
                    Value::Integer(at),
                    Value::Integer(i64::from(limit.min(100))),
                ],
            )
            .await?;
        let mut report = DrainReport {
            dead: damaged,
            ..DrainReport::default()
        };
        for row in rows {
            let Ok(decision) = serde_json::from_str::<Decision>(&row.decision) else {
                let results = store.txn(vec![Statement::with_params(
                    "UPDATE decision_outbox SET state = 'dead', last_error = 'undecodable'
                     WHERE scope_id = ?1 AND decision_id = ?2 AND state = 'pending' AND attempts = ?3",
                    vec![
                        Value::from(row.scope_id),
                        Value::from(row.decision_id),
                        Value::Integer(i64::from(row.attempts)),
                    ],
                )]).await?;
                if changed(&results) {
                    report.dead += 1;
                }
                continue;
            };
            let result = ledger.append_once(decision).await;
            let params = vec![
                Value::from(row.scope_id),
                Value::from(row.decision_id),
                Value::Integer(at),
            ];
            match result {
                Ok(_) => {
                    let results = store.txn(vec![Statement::with_params(
                        "UPDATE decision_outbox SET state = 'appended', appended = ?3, last_error = NULL
                         WHERE scope_id = ?1 AND decision_id = ?2 AND state IN ('pending', 'dead')",
                        params,
                    )]).await?;
                    // A row a concurrent drain already acknowledged changes
                    // nothing here and is counted once, by that drain.
                    if changed(&results) {
                        report.appended += 1;
                    }
                }
                Err(error) => {
                    let attempts = row.attempts.saturating_add(1);
                    let delay = 1_i64
                        .checked_shl(row.attempts.min(9))
                        .unwrap_or(300)
                        .min(300);
                    let mut params = params;
                    // A successful overlapping append may acknowledge even a dead row;
                    // a failed append may only advance the attempt it observed.
                    params.pop();
                    params.push(Value::Integer(at.saturating_add(delay)));
                    params.push(Value::Integer(i64::from(row.attempts)));
                    params.push(Value::from(if attempts >= 20 { "dead" } else { "pending" }));
                    params.push(Value::from(error.kind()));
                    let results = store.txn(vec![Statement::with_params(
                        "UPDATE decision_outbox SET attempts = attempts + 1, next_attempt = ?3,
                             last_error = ?6, state = ?5
                         WHERE scope_id = ?1 AND decision_id = ?2 AND state = 'pending' AND attempts = ?4",
                        params,
                    )]).await?;
                    if !changed(&results) {
                        // Another drain moved the row first; it counts it.
                    } else if attempts >= 20 {
                        report.dead += 1;
                    } else {
                        report.retried += 1;
                    }
                }
            }
        }
        store
            .txn(vec![Statement::with_params(
                "DELETE FROM decision_outbox WHERE (scope_id, decision_id) IN
             (SELECT scope_id, decision_id FROM decision_outbox
              WHERE state = 'appended' AND appended < ?1
              ORDER BY appended, scope_id, decision_id LIMIT 500)",
                vec![Value::Integer(at.saturating_sub(7 * 24 * 60 * 60))],
            )])
            .await?;
        Ok(report)
    }

    /// Read health in one aggregate statement through the leader.
    ///
    /// This deliberately crosses scopes: it returns only counts and age,
    /// never identifiers or Decision payloads, for deployment preflight/metrics.
    /// The database clock supplies age because this interface takes no clock.
    ///
    /// # Errors
    /// Store failures or an absent aggregate result.
    pub async fn status(store: &impl ReadStore) -> Result<OutboxStatus, Error> {
        store.query_consistent(
            "SELECT COUNT(CASE WHEN state = 'pending' THEN 1 END) AS pending,
                    COUNT(CASE WHEN state = 'dead' THEN 1 END) AS dead,
                    COALESCE(MAX(0, unixepoch() - MIN(CASE WHEN state = 'pending' THEN created END)), 0)
                        AS oldest_pending_age_secs
             FROM decision_outbox WHERE state IN ('pending', 'dead')", vec![],
        ).await?.pop().ok_or_else(|| Error::Integrity("outbox aggregate missing".to_owned()))
    }
}

/// Whether the one guarded UPDATE of a drain step matched its row.
fn changed(results: &[rahi_store::ExecuteResult]) -> bool {
    results
        .first()
        .is_some_and(|result| result.rows_affected == 1)
}
