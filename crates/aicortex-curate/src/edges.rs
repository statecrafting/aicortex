//! Edges that no memory backs any more (spec 034 B-11, B-12, FR-009, D-41): a
//! second pass of the enrichment worker.

use std::collections::BTreeSet;

use aicortex_store::curation_runs::{
    ActionKind, CurationRun, CurationState, Mark, Retirement, RunAction, RunPlan, SubjectKind,
};
use aicortex_store::curation_tables::Worker;
use aicortex_store::{CurationRepo, DecisionOutbox, ScopeId};
use aicortex_types::Scope;
use rahi_ledger::Decision;
use rahi_store::{Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, UnixSeconds};
use serde::Deserialize;

use crate::worker::{
    Next, Pass, admit, commit, decision, end_abandoned, finish, lease_key, next_plan,
    status_only_while,
};

/// The most edges one run retires.
pub const EDGE_BATCH: u32 = 100;

/// That the latest extraction of the memory `m` is newer than the edge and
/// found nothing.
const EMPTIED: &str = "EXISTS (SELECT 1 FROM extraction x
    WHERE x.scope_id = ?1 AND x.memory_id = m.id
      AND x.extractor_version > edge.extractor_version
      AND x.extractor_version = (SELECT MAX(l.extractor_version) FROM extraction l
          WHERE l.scope_id = ?1 AND l.memory_id = m.id)
      AND NOT EXISTS (SELECT 1 FROM mention n
          WHERE n.scope_id = ?1 AND n.memory_id = m.id
            AND n.extractor_version = x.extractor_version))";

/// The edges of scope `?1` that no source backs. A source backs an edge while
/// it is active, or waits in quarantine, unless the latest extraction of it is
/// newer than the edge and found nothing: then 017 left the edge for this pass.
///
/// `CROSS JOIN` keeps the store to this order, from an edge to its sources: left
/// to choose, it reads every active memory of the scope for each edge.
///
/// Left alone are an edge in an open contradiction, which a person decides, and
/// one that this worker retired before: a person brought it back.
fn is_unbacked() -> String {
    format!(
        "edge.scope_id = ?1 AND edge.status = 'active'
    AND EXISTS (SELECT 1 FROM edge_source s
        WHERE s.scope_id = ?1 AND s.edge_id = edge.edge_id)
    AND NOT EXISTS (SELECT 1 FROM edge_source s
        CROSS JOIN memory m ON m.scope_id = s.scope_id AND m.id = s.memory_id
        WHERE s.scope_id = ?1 AND s.edge_id = edge.edge_id
          AND m.status IN ('active', 'quarantined')
          AND NOT {EMPTIED})
    AND NOT EXISTS (SELECT 1 FROM contradiction c
        WHERE c.scope_id = ?1 AND c.status = 'open' AND edge.edge_id IN (c.edge_a, c.edge_b))
    AND NOT EXISTS (SELECT 1 FROM curation_action a
        WHERE a.scope_id = ?1 AND a.worker = 'enrich' AND a.retires = 1
          AND a.subject_kind = 'edge' AND a.subject = edge.edge_id)"
    )
}

#[derive(Deserialize)]
struct EdgeRow {
    edge_id: String,
    unproven: i64,
}

/// Retire one bounded batch of the scope's edges that no memory backs, under
/// the enrichment worker's configuration, lease and budget.
///
/// Where a source is still there and only the extractor found nothing in it,
/// that is no proof, and the plan is held for the scope's owner (B-12).
///
/// # Errors
///
/// [`Error::Conflict`] when another pass took the lease over; the store's
/// error otherwise.
pub async fn retire_edges(
    store: &StoreHandle,
    scope: &Scope,
    now: UnixSeconds,
) -> Result<Pass, Error> {
    let config = CurationRepo::config(store, scope, Worker::Enrich).await?;
    if !config.enabled {
        return Ok(Pass::Off);
    }
    let lease = store
        .lease(&lease_key(&ScopeId::of(scope), Worker::Enrich))
        .await?;
    let result = under_lease(store, scope, now).await;
    lease.release().await;
    result
}

async fn under_lease(store: &StoreHandle, scope: &Scope, now: UnixSeconds) -> Result<Pass, Error> {
    let worker = Worker::Enrich;
    end_abandoned(store, scope, worker, now).await?;
    let next = next_plan(store, scope, worker, EDGE_BATCH, now, |limit| {
        unbacked(store, scope, limit)
    })
    .await?;
    let (plan, limit) = match next {
        Next::Plan(plan, limit) => (plan, limit),
        Next::End(pass) => return Ok(pass),
    };
    let units = u32::try_from(plan.retirements.len()).unwrap_or(limit);
    let run = match admit(store, scope, &plan, units, now).await? {
        Ok(run) => run,
        Err(pass) => return Ok(pass),
    };
    let Some(by) = CurationRepo::configured_by(store, scope, worker).await? else {
        return finish(store, scope, &run, CurationState::Failed, false, now).await;
    };
    let decision = decision(scope, &run, &by);
    for item in &plan.retirements {
        retire_one(store, scope, &run, &decision, &item.subject, now).await?;
    }
    let more = units == limit;
    finish(store, scope, &run, CurationState::Completed, more, now).await
}

/// The edges of scope `?1` to retire, at most `?2` of them. Public so that a
/// test can ask the store how it reads them.
#[doc(hidden)]
#[must_use]
pub fn unbacked_sql() -> String {
    format!(
        "SELECT edge.edge_id AS edge_id,
                    EXISTS (SELECT 1 FROM edge_source s
                        CROSS JOIN memory m ON m.scope_id = s.scope_id AND m.id = s.memory_id
                        WHERE s.scope_id = ?1 AND s.edge_id = edge.edge_id
                          AND m.status IN ('active', 'quarantined')) AS unproven,
                    (SELECT MAX(CASE WHEN m.status IN ('active', 'quarantined')
                            THEN (SELECT MAX(x.at) FROM extraction x
                                WHERE x.scope_id = ?1 AND x.memory_id = m.id)
                            ELSE m.updated END)
                        FROM edge_source s
                        CROSS JOIN memory m ON m.scope_id = s.scope_id AND m.id = s.memory_id
                        WHERE s.scope_id = ?1 AND s.edge_id = edge.edge_id) AS since
                 FROM edge WHERE {}
                 ORDER BY unproven DESC, since, edge_id LIMIT ?2",
        is_unbacked()
    )
}

/// The plan to retire at most `limit` edges. Those without proof come first and
/// have a plan of their own, so what has proof does not change a plan that
/// waits. Each kind comes in the order it lost its backing.
async fn unbacked(store: &StoreHandle, scope: &Scope, limit: u32) -> Result<RunPlan, Error> {
    let rows: Vec<EdgeRow> = store
        .query_consistent(
            unbacked_sql(),
            vec![Value::from(&ScopeId::of(scope)), Value::from(limit)],
        )
        .await?;
    let unproven_empty = rows.first().is_some_and(|row| row.unproven != 0);
    let retirements: BTreeSet<Retirement> = rows
        .into_iter()
        .filter(|row| (row.unproven != 0) == unproven_empty)
        .map(|row| Retirement {
            action: ActionKind::Supersede,
            subject_kind: SubjectKind::Edge,
            subject: row.edge_id,
            successor: None,
        })
        .collect();
    Ok(RunPlan {
        worker: Worker::Enrich,
        retirements,
        creations: 0,
        partial: false,
        unproven_empty,
    })
}

fn mark(status: &str) -> Mark {
    Mark {
        status: status.to_owned(),
        by: None,
    }
}

/// Retire the edge `id` while nothing backs it: its status, the run's record of
/// it and the Decision, in one transaction. When something backs it by now, the
/// store refuses the transaction, because `edge.status` is NOT NULL
/// ([`status_only_while`]), and the edge stays as it is.
async fn retire_one(
    store: &StoreHandle,
    scope: &Scope,
    run: &CurationRun,
    decision: &Decision,
    id: &str,
    now: UnixSeconds,
) -> Result<(), Error> {
    let mut txn = TxnBuilder::new();
    txn.push(DecisionOutbox::stage(scope, decision, now)?);
    txn.push(Statement::with_params(
        format!(
            "UPDATE edge SET status = {} WHERE scope_id = ?1 AND edge_id = ?2",
            status_only_while(&is_unbacked(), "'superseded'")
        ),
        vec![Value::from(&ScopeId::of(scope)), Value::from(id)],
    ));
    let action = RunAction {
        action: ActionKind::Supersede,
        subject_kind: SubjectKind::Edge,
        subject: id.to_owned(),
        prior: Some(mark("active")),
        new: mark("superseded"),
    };
    CurationRepo::stage_action(&mut txn, scope, &run.id, &action, now)?;
    commit(store, scope, run, txn).await
}

/// Stage that the edges this worker retired and the memory `?2` is a source of
/// are active again, because the memory is. One whose fact another active edge
/// states by now stays as it is. So does one that the owner released because an
/// extraction found nothing, unless this memory still backs it: bringing the
/// memory back does not take back their word.
pub(crate) fn stage_edges_back(txn: &mut TxnBuilder, scope_id: &ScopeId, memory: &str) {
    txn.push(Statement::with_params(
        format!(
            "UPDATE OR IGNORE edge SET status = 'active'
             WHERE scope_id = ?1 AND status = 'superseded'
               AND EXISTS (SELECT 1 FROM edge_source s
                   JOIN curation_action a ON a.scope_id = s.scope_id AND a.subject = s.edge_id
                   JOIN curation_run r ON r.scope_id = a.scope_id AND r.run_id = a.run_id
                   LEFT JOIN curation_run h
                       ON h.scope_id = r.scope_id AND h.run_id = r.released_plan
                   JOIN memory m ON m.scope_id = s.scope_id AND m.id = s.memory_id
                   WHERE s.scope_id = ?1 AND s.edge_id = edge.edge_id AND s.memory_id = ?2
                     AND a.worker = 'enrich' AND a.retires = 1 AND a.subject_kind = 'edge'
                     AND (h.hold_reason IS NOT 'empty_result' OR NOT {EMPTIED}))"
        ),
        vec![Value::from(scope_id), Value::from(memory)],
    ));
}

/// Make the edge `id` active again, for an undo. Whether it is now.
pub(crate) async fn edge_back(
    store: &StoreHandle,
    scope: &Scope,
    decision: &Decision,
    id: &str,
    now: UnixSeconds,
) -> Result<bool, Error> {
    let mut txn = TxnBuilder::new();
    txn.push(DecisionOutbox::stage(scope, decision, now)?);
    txn.push(Statement::with_params(
        "UPDATE OR IGNORE edge SET status = 'active'
         WHERE scope_id = ?1 AND edge_id = ?2 AND status = 'superseded'",
        vec![Value::from(&ScopeId::of(scope)), Value::from(id)],
    ));
    let results = store.txn(txn.into_statements()).await?;
    Ok(results
        .last()
        .is_some_and(|result| result.rows_affected > 0))
}

/// Whether the edge `id` is active.
pub(crate) async fn edge_is_active(
    store: &StoreHandle,
    scope: &Scope,
    id: &str,
) -> Result<bool, Error> {
    #[derive(Deserialize)]
    struct Id {
        #[serde(rename = "edge_id")]
        _id: String,
    }
    let rows: Vec<Id> = store
        .query_consistent(
            "SELECT edge_id FROM edge
             WHERE scope_id = ?1 AND edge_id = ?2 AND status = 'active'",
            vec![Value::from(&ScopeId::of(scope)), Value::from(id)],
        )
        .await?;
    Ok(!rows.is_empty())
}
