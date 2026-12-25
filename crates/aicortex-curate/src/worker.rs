//! What every curation worker shares (spec 034 B-1, B-7, B-10 to B-13): the
//! lease, the run it opens for its plan, and the Decision its changes name.
//!
//! The lease keeps two passes of one worker apart. A change is an `INSERT`
//! beside an `UPDATE`, which rahi's fenced batch does not take, so what fences
//! it is the run (D-16): whoever takes the lease first ends every run still
//! open, and a change of a run that has ended aborts its transaction.

use aicortex_store::curation_runs::{Admission, CurationRun, CurationState, RunPlan};
use aicortex_store::curation_tables::Worker;
use aicortex_store::{CurationRepo, ReasonCode, ScopeId};
use aicortex_types::{MemoryId, Scope};
use rahi_ledger::{Decision, DecisionId, DecisionKind, Outcome};
use rahi_store::{Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, Sub, UnixSeconds};

/// The Decision kind of a run's changes (B-7).
pub const KIND_RUN: &str = "curation.run";

/// The lease of one `(scope, worker)` (B-1).
#[must_use]
pub fn lease_key(scope: &ScopeId, worker: Worker) -> String {
    format!("aicortex.curation.{}.{}", worker.label(), scope.as_str())
}

/// What one pass of a worker over one scope came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pass {
    /// The worker is not enabled in the scope (B-8).
    Off,
    /// There was nothing to do, and no run was recorded.
    Idle,
    /// A held plan waits for the scope's owner; nothing else is planned until
    /// it is released (B-11, D-17).
    Waiting {
        /// The held plan.
        plan: String,
    },
    /// The run ended.
    Ran {
        /// The run as recorded, its counts included.
        run: Box<CurationRun>,
        /// Whether there may be more to do now.
        more: bool,
    },
}

/// End every run of `worker` still open. The caller holds the lease, so each
/// belongs to a pass that lost it or stopped (FR-006). What that pass
/// committed stays, and is no longer due; the rest is planned again.
pub(crate) async fn end_abandoned(
    store: &StoreHandle,
    scope: &Scope,
    worker: Worker,
    now: UnixSeconds,
) -> Result<(), Error> {
    loop {
        let open = CurationRepo::open_runs(store, scope, worker).await?;
        if open.is_empty() {
            return Ok(());
        }
        for run in open {
            CurationRepo::finish(store, scope, &run.id, CurationState::Failed, now).await?;
        }
    }
}

/// What a worker would do next.
pub(crate) trait Planned {
    /// The plan the valve judges.
    fn plan(&self) -> &RunPlan;

    /// Whether a pass has nothing to do.
    fn is_idle(&self) -> bool {
        self.plan().retirements.is_empty()
    }
}

/// Whether a pass has something to run.
pub(crate) enum Next<P> {
    /// This plan, made for at most so many items.
    Plan(P, u32),
    /// Nothing: the pass ends so.
    End(Pass),
}

/// The plan of this pass, which `make` builds for at most a number of items.
///
/// A list of due items grows, so without this every pass would hold another
/// plan. The plan that waits is made again at its own size: items come in one
/// order, so it is the same plan until one of them is no longer due. Then it
/// is withdrawn and what is due now is judged afresh (D-17).
pub(crate) async fn next_plan<P, F>(
    store: &StoreHandle,
    scope: &Scope,
    worker: Worker,
    batch: u32,
    now: UnixSeconds,
    make: impl Fn(u32) -> F,
) -> Result<Next<P>, Error>
where
    P: Planned,
    F: Future<Output = Result<P, Error>>,
{
    if let Some(held) = CurationRepo::waiting(store, scope, worker).await? {
        let again = make(held.retirements).await?;
        if again.plan().digest() == held.digest {
            return Ok(if held.released {
                Next::Plan(again, held.retirements)
            } else {
                Next::End(Pass::Waiting { plan: held.plan })
            });
        }
        CurationRepo::withdraw(store, scope, &held.plan, now).await?;
    }
    let plan = make(batch).await?;
    Ok(if plan.is_idle() {
        Next::End(Pass::Idle)
    } else {
        Next::Plan(plan, batch)
    })
}

/// A value for the `status` column of `memory` or `edge` that refuses the whole
/// transaction unless `condition` holds: without an `ELSE` the value is NULL
/// then, and both columns are `status TEXT NOT NULL` (`migrations.rs` and
/// `graph_tables.rs` of the store). So no row ever gets a NULL status, and
/// [`commit`] takes the refusal for an item that changed.
pub(crate) fn status_only_while(condition: &str, status: &str) -> String {
    format!("CASE WHEN {condition} THEN {status} END")
}

/// Commit one unit of `run`. A conflict means that a memory changed, which is
/// no failure, or that the run was ended by whoever holds the lease now, which
/// stops this pass.
///
/// Every guard here refuses by writing NULL where the schema forbids it. The
/// store reports that as [`Error::Conflict`] too, as it does a lost race.
pub(crate) async fn commit(
    store: &StoreHandle,
    scope: &Scope,
    run: &CurationRun,
    txn: TxnBuilder,
) -> Result<(), Error> {
    match store.txn(txn.into_statements()).await {
        Err(Error::Conflict(detail)) => {
            let current = CurationRepo::run(store, scope, &run.id).await?;
            if current.is_some_and(|run| run.state == CurationState::Running) {
                return Ok(());
            }
            Err(Error::Conflict(detail))
        }
        other => other.map(|_| ()),
    }
}

/// Open a run for `plan` and pay for examining `units` memories (B-10). The
/// error is how the pass ends when it may not go on.
pub(crate) async fn admit(
    store: &StoreHandle,
    scope: &Scope,
    plan: &RunPlan,
    units: u32,
    now: UnixSeconds,
) -> Result<Result<CurationRun, Pass>, Error> {
    let run = match CurationRepo::begin(store, scope, plan, now).await? {
        Admission::Off => return Ok(Err(Pass::Off)),
        Admission::Held { plan, .. } => return Ok(Err(Pass::Waiting { plan })),
        Admission::Running(run) => run,
    };
    if CurationRepo::spend(store, scope, &run.id, units, now).await? {
        return Ok(Ok(run));
    }
    finish(store, scope, &run, CurationState::Exhausted, false, now)
        .await
        .map(Err)
}

/// End `run` and report it.
pub(crate) async fn finish(
    store: &StoreHandle,
    scope: &Scope,
    run: &CurationRun,
    state: CurationState,
    more: bool,
    now: UnixSeconds,
) -> Result<Pass, Error> {
    CurationRepo::finish(store, scope, &run.id, state, now).await?;
    let run = CurationRepo::run(store, scope, &run.id)
        .await?
        .ok_or_else(|| Error::Conflict("the scope was erased during a curation run".to_owned()))?;
    Ok(Pass::Ran {
        run: Box::new(run),
        more,
    })
}

/// The Decision every change of `run` names. It is staged beside each change
/// and stored once, so a run that changed nothing records none. Its actor is
/// the subject who configured the worker, because the run follows from that
/// (D-18). It holds ids and planned counts, never content.
#[must_use]
pub(crate) fn decision(scope: &Scope, run: &CurationRun, configured_by: &Sub) -> Decision {
    Decision::new(
        DecisionId::new(format!("{KIND_RUN}-{}", run.id)),
        DecisionKind::new(KIND_RUN),
        configured_by.clone(),
        Outcome::Allow,
        "a curation worker changed memories within its admitted plan",
    )
    .with_payload(serde_json::json!({
        "scope": scope.to_string(),
        "reason_code": ReasonCode::CurationRun.label(),
        "run": run.id,
        "worker": run.worker.label(),
        "planned_retirements": run.planned_retirements,
        "planned_creations": run.planned_creations,
    }))
}

/// The condition that nothing about the row `memory` of scope `?1` waits for a
/// person: no open review item names it, alone or in a pair, and no open
/// contradiction rests on an edge it is a source of (D-28).
pub(crate) const SETTLED: &str = "NOT EXISTS (SELECT 1 FROM review_item r
        WHERE r.scope_id = ?1 AND r.state = 'open'
          AND instr('+' || r.subject || '+', '+' || memory.id || '+') > 0)
    AND NOT EXISTS (SELECT 1 FROM contradiction c
        JOIN edge_source s ON s.scope_id = c.scope_id AND s.edge_id IN (c.edge_a, c.edge_b)
        WHERE c.scope_id = ?1 AND c.status = 'open' AND s.memory_id = memory.id)";

/// Abort the transaction unless `id` is still [`SETTLED`]: a NULL status is
/// refused.
pub(crate) fn still_settled(scope_id: &ScopeId, id: MemoryId) -> Statement {
    Statement::with_params(
        format!(
            "UPDATE memory SET status = CASE WHEN {SETTLED} THEN status END
             WHERE scope_id = ?1 AND id = ?2"
        ),
        vec![Value::from(scope_id), Value::from(id.to_string())],
    )
}
