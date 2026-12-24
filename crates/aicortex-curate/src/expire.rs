//! The expiry worker (spec 034 B-5): the pass of 014 B-5, run as curation, so
//! that it is off until a scope enables it, passes the retirement valve, and
//! records what it changed.
//!
//! Expiry is a status change and never a delete.

use std::collections::BTreeSet;

use aicortex_store::curation_runs::{
    ActionKind, CurationRun, CurationState, Retirement, RunAction, RunPlan, SubjectKind,
};
use aicortex_store::curation_tables::Worker;
use aicortex_store::{Counters, CurationRepo, DecisionOutbox, DecisionRefRepo, RefKind, ScopeId};
use aicortex_types::{MemoryId, Scope, Status};
use rahi_ledger::Decision;
use rahi_store::{Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, UnixSeconds};
use serde::Deserialize;

use crate::review::{load, memory_update, sql_seconds};
use crate::worker::{Pass, admit, decision, end_abandoned, finish, lease_key};

/// The most memories one run expires.
pub const EXPIRE_BATCH: u32 = 100;

const DUE_SQL: &str = "SELECT id FROM memory
    WHERE scope_id = ?1 AND status = 'active' AND valid_until IS NOT NULL AND valid_until <= ?2
    ORDER BY valid_until, id LIMIT ?3";

#[derive(Deserialize)]
struct DueRow {
    id: String,
}

/// Expire one bounded batch of the scope's memories whose `valid_until` has
/// passed at `now`, oldest first.
///
/// # Errors
///
/// [`Error::Conflict`] when another pass took the lease over; the store's
/// error otherwise. What was committed before an error stays, and the next
/// pass does the rest.
pub async fn expire(store: &StoreHandle, scope: &Scope, now: UnixSeconds) -> Result<Pass, Error> {
    if !CurationRepo::config(store, scope, Worker::Expire)
        .await?
        .enabled
    {
        return Ok(Pass::Off);
    }
    let lease = store
        .lease(&lease_key(&ScopeId::of(scope), Worker::Expire))
        .await?;
    let result = under_lease(store, scope, now).await;
    lease.release().await;
    result
}

async fn under_lease(store: &StoreHandle, scope: &Scope, now: UnixSeconds) -> Result<Pass, Error> {
    end_abandoned(store, scope, Worker::Expire, now).await?;
    let mut limit = EXPIRE_BATCH;
    let mut plan = None;
    // A plan grows as more memories fall due, so without this every pass would
    // hold another plan. The one that waits is made again at its own size: the
    // due memories come in one order, so it is the same plan until one of its
    // memories is no longer due. Then it is judged afresh (D-17).
    if let Some(held) = CurationRepo::waiting(store, scope, Worker::Expire).await? {
        let again = due(store, scope, held.retirements, now).await?;
        if again.digest() == held.digest {
            if !held.released {
                return Ok(Pass::Waiting { plan: held.plan });
            }
            limit = held.retirements;
            plan = Some(again);
        } else {
            CurationRepo::withdraw(store, scope, &held.plan, now).await?;
        }
    }
    let plan = match plan {
        Some(plan) => plan,
        None => due(store, scope, limit, now).await?,
    };
    if plan.retirements.is_empty() {
        return Ok(Pass::Idle);
    }
    let units = u32::try_from(plan.retirements.len()).unwrap_or(limit);
    let run = match admit(store, scope, &plan, units, now).await? {
        Ok(run) => run,
        Err(pass) => return Ok(pass),
    };
    let Some(by) = CurationRepo::configured_by(store, scope, Worker::Expire).await? else {
        return finish(store, scope, &run, CurationState::Failed, false, now).await;
    };
    let decision = decision(scope, &run, &by);
    for item in &plan.retirements {
        let id = MemoryId::parse(&item.subject)
            .map_err(|_| Error::Integrity("a due memory's id does not parse".to_owned()))?;
        expire_one(store, scope, &run, &decision, id, now).await?;
    }
    finish(
        store,
        scope,
        &run,
        CurationState::Completed,
        units == limit,
        now,
    )
    .await
}

/// The plan to expire the scope's memories due at `now`, at most `limit`, the
/// longest due first.
async fn due(
    store: &StoreHandle,
    scope: &Scope,
    limit: u32,
    now: UnixSeconds,
) -> Result<RunPlan, Error> {
    let rows: Vec<DueRow> = store
        .query_consistent(
            DUE_SQL,
            vec![
                Value::from(&ScopeId::of(scope)),
                Value::Integer(sql_seconds(now)?),
                Value::from(limit),
            ],
        )
        .await?;
    let retirements: BTreeSet<Retirement> = rows
        .into_iter()
        .map(|row| Retirement {
            action: ActionKind::Expire,
            subject_kind: SubjectKind::Memory,
            subject: row.id,
            successor: None,
        })
        .collect();
    Ok(RunPlan {
        worker: Worker::Expire,
        retirements,
        creations: 0,
        partial: false,
        unproven_empty: false,
    })
}

/// Expire one memory: its status, its counters, the run's record of it, the
/// Decision and the reference to it, in one transaction. A memory that
/// changed since it was read is left for the next pass.
async fn expire_one(
    store: &StoreHandle,
    scope: &Scope,
    run: &CurationRun,
    decision: &Decision,
    id: MemoryId,
    now: UnixSeconds,
) -> Result<(), Error> {
    let scope_id = ScopeId::of(scope);
    let Some((mut memory, record)) = load(store, scope, id).await? else {
        return Ok(());
    };
    if memory.status != Status::Active {
        return Ok(());
    }
    let prior = memory.status;
    memory.status = Status::Expired;
    memory.updated = now;
    let mut txn = TxnBuilder::new();
    txn.push(DecisionOutbox::stage(scope, decision, now)?);
    // `valid_until` is a column of its own, so the record does not show that
    // it was moved: no longer due writes NULL and aborts.
    txn.push(Statement::with_params(
        "UPDATE memory SET status = CASE WHEN valid_until <= ?3 THEN status END
         WHERE scope_id = ?1 AND id = ?2",
        vec![
            Value::from(&scope_id),
            Value::from(id.to_string()),
            Value::Integer(sql_seconds(now)?),
        ],
    ));
    txn.push(memory_update(&scope_id, &memory, prior.label(), &record)?);
    Counters::adjust(&mut txn, &scope_id, memory.kind, &prior, -1);
    Counters::adjust(&mut txn, &scope_id, memory.kind, &memory.status, 1);
    DecisionRefRepo::stage(
        &mut txn,
        scope,
        id,
        decision.id.as_str(),
        RefKind::Curate,
        now,
    );
    let action = RunAction {
        action: ActionKind::Expire,
        subject_kind: SubjectKind::Memory,
        subject: id.to_string(),
        prior: Some(prior.into()),
        new: memory.status.into(),
    };
    CurationRepo::stage_action(&mut txn, scope, &run.id, &action, now)?;
    match store.txn(txn.into_statements()).await {
        Err(Error::Conflict(detail)) => {
            // The memory changed, which is no failure, or the run was ended
            // by whoever holds the lease now, which stops this pass.
            let current = CurationRepo::run(store, scope, &run.id).await?;
            if current.is_some_and(|run| run.state == CurationState::Running) {
                return Ok(());
            }
            Err(Error::Conflict(detail))
        }
        other => other.map(|_| ()),
    }
}
