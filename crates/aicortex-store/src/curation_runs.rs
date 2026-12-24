//! Curation runs: the retirement valve, held plans, run actions and the
//! budget (spec 034 B-7, B-10 to B-13), over [`crate::curation_tables`].
//!
//! The valve is decided by the statement that opens a run, not by a read
//! before it, so two concurrent runs cannot both pass on the same allowance.
//! An open run reserves the retirements it planned, and every change it makes
//! is staged beside the change itself and refused once the plan is used up.

use std::collections::BTreeSet;

use aicortex_types::{Scope, Status};
use rahi_ledger::{Decision, DecisionId, DecisionKind, Outcome};
use rahi_store::{Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, Sub, UnixSeconds};
use serde::Deserialize;
use uuid::Uuid;

use crate::curation_tables::{
    CurationRepo, DEFAULT_BUDGET_UNITS, DEFAULT_WINDOW_SECS, Worker, check_label, labels,
};
use crate::scope_repo::seconds_to_sql;
use crate::{DecisionOutbox, ReasonCode, ScopeId};

/// The Decision kind of an operator's release of a held plan (B-11).
pub const KIND_RELEASE: &str = "curation.release";

/// The most actions one page of a run's record returns.
pub const MAX_ACTION_ROWS: u32 = 500;

labels! {
    /// Where a run is.
    CurationState {
        /// Admitted, and still reserving what it planned.
        Running => "running",
        /// Refused by the valve or the empty rule; it wrote nothing (B-11, B-12).
        Held => "held",
        /// Finished its plan.
        Completed => "completed",
        /// Stopped because the scope's budget ran out (B-10).
        Exhausted => "exhausted",
        /// Stopped for another reason, a lost lease included.
        Failed => "failed",
    }
}

labels! {
    /// Why a plan was held.
    HoldReason {
        /// Over the number of retirements per window (B-11).
        RetirementLimit => "retirement_limit",
        /// Over the share of the worker's own live outputs (B-11).
        RetirementShare => "retirement_share",
        /// Empty where the live result is not, without proof (B-12).
        EmptyResult => "empty_result",
    }
}

labels! {
    /// What one action did.
    ActionKind {
        /// Created the subject.
        Create => "create",
        /// Superseded it.
        Supersede => "supersede",
        /// Expired it.
        Expire => "expire",
        /// Quarantined it.
        Quarantine => "quarantine",
        /// Changed its kind; the marks hold kind labels (B-4).
        Reclassify => "reclassify",
    }
}

impl ActionKind {
    /// Whether the action removes its subject from active recall (B-11).
    #[must_use]
    pub const fn retires(self) -> bool {
        matches!(self, Self::Supersede | Self::Expire | Self::Quarantine)
    }
}

labels! {
    /// What an action acted on (B-11).
    SubjectKind {
        /// A memory.
        Memory => "memory",
        /// A graph edge.
        Edge => "edge",
        /// Another derived item.
        Derived => "derived",
    }
}

/// One retirement a run intends to make.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Retirement {
    /// How the subject is retired.
    pub action: ActionKind,
    /// What it is.
    pub subject_kind: SubjectKind,
    /// Its id.
    pub subject: String,
    /// What replaces it, when that exists before the run does.
    pub successor: Option<String>,
}

/// Everything a run intends, computed before it commits anything (B-11).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunPlan {
    /// The worker.
    pub worker: Worker,
    /// Every retirement.
    pub retirements: BTreeSet<Retirement>,
    /// How many outputs it creates.
    pub creations: u32,
    /// The result was cut short, so it may retire nothing (B-13).
    pub partial: bool,
    /// The result is empty where the live one is not, and the caller found
    /// none of B-12's proofs that the source is empty.
    pub unproven_empty: bool,
}

impl RunPlan {
    /// The identity of the plan: a digest over ids, labels and counts, so a
    /// release admits this plan and no other (B-11, D-12).
    #[must_use]
    pub fn digest(&self) -> String {
        let mut lines = format!(
            "{}\n{}\n{}",
            self.worker.label(),
            self.creations,
            self.unproven_empty
        );
        for item in &self.retirements {
            for part in [
                item.action.label(),
                item.subject_kind.label(),
                &item.subject,
                item.successor.as_deref().unwrap_or(""),
            ] {
                lines.push('\n');
                lines.push_str(part);
            }
        }
        crate::hex_digest(lines.as_bytes())
    }

    fn validate(&self) -> Result<(), Error> {
        if self.partial && (!self.retirements.is_empty() || self.unproven_empty) {
            return Err(Error::Validation(
                "a partial result retires nothing and proves nothing empty".to_owned(),
            ));
        }
        for item in &self.retirements {
            if !item.action.retires() {
                return Err(Error::Validation(format!(
                    "{} is not a retirement",
                    item.action.label()
                )));
            }
            check_id(&item.subject)?;
            item.successor.as_deref().map_or(Ok(()), check_id)?;
        }
        Ok(())
    }
}

/// A status, and the successor it names, before or after an action (B-7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mark {
    /// The status label, or the kind label for a reclassification.
    pub status: String,
    /// The superseding id, when the status names one.
    pub by: Option<String>,
}

impl From<Status> for Mark {
    fn from(status: Status) -> Self {
        Self {
            status: status.label().to_owned(),
            by: status.superseded_by().map(|id| id.to_string()),
        }
    }
}

/// One change a run made, enough to reverse it (B-7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunAction {
    /// What it did.
    pub action: ActionKind,
    /// What it acted on.
    pub subject_kind: SubjectKind,
    /// The subject's id.
    pub subject: String,
    /// Its status before, absent only for a creation.
    pub prior: Option<Mark>,
    /// Its status after.
    pub new: Mark,
}

/// One recorded action, with its position in the scope's record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedAction {
    /// The position; a later action has a greater one.
    pub seq: i64,
    /// The action.
    pub action: RunAction,
}

/// A run as recorded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CurationRun {
    /// The run's id.
    pub id: String,
    /// The worker.
    pub worker: Worker,
    /// Where it is.
    pub state: CurationState,
    /// Why it was held.
    pub hold_reason: Option<HoldReason>,
    /// Retirements it planned.
    pub planned_retirements: u32,
    /// Outputs it planned.
    pub planned_creations: u32,
    /// Retirements the window already held when it asked.
    pub window_used: u32,
    /// Retirements the window allowed at that moment, both limits applied.
    pub valve_limit: u32,
    /// The worker's own live outputs at that moment.
    pub live_outputs: u32,
    /// The held plan whose release admitted it.
    pub released_plan: Option<String>,
    /// Retirements made.
    pub retired: u32,
    /// Outputs created.
    pub created: u32,
    /// When it asked to start.
    pub started: UnixSeconds,
}

/// What asking to run a plan came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Admission {
    /// The worker is not enabled in this scope; nothing was recorded (B-8).
    Off,
    /// The run may proceed.
    Running(CurationRun),
    /// The run was held and wrote nothing but this record (B-11, B-12).
    Held {
        /// The held run.
        run: CurationRun,
        /// The held plan to release: this run's, or the earlier run's that
        /// already waits with the same plan.
        plan: String,
    },
}

#[derive(Deserialize)]
struct RunRow {
    run_id: String,
    worker: String,
    state: String,
    hold_reason: Option<String>,
    planned_retirements: u32,
    planned_creations: u32,
    window_used: u32,
    valve_limit: u32,
    live_outputs: u32,
    released_plan: Option<String>,
    retired: u32,
    created: u32,
    started: u64,
}

impl TryFrom<RunRow> for CurationRun {
    type Error = Error;

    fn try_from(row: RunRow) -> Result<Self, Error> {
        Ok(Self {
            id: row.run_id,
            worker: Worker::read(&row.worker)?,
            state: CurationState::read(&row.state)?,
            hold_reason: row
                .hold_reason
                .as_deref()
                .map(HoldReason::read)
                .transpose()?,
            planned_retirements: row.planned_retirements,
            planned_creations: row.planned_creations,
            window_used: row.window_used,
            valve_limit: row.valve_limit,
            live_outputs: row.live_outputs,
            released_plan: row.released_plan,
            retired: row.retired,
            created: row.created,
            started: UnixSeconds::new(row.started),
        })
    }
}

#[derive(Deserialize)]
struct ActionRow {
    seq: i64,
    action: String,
    subject_kind: String,
    subject: String,
    prior_status: Option<String>,
    prior_by: Option<String>,
    new_status: String,
    new_by: Option<String>,
}

/// A held plan no run has used yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WaitingPlan {
    /// The held plan's id, which is the held run's.
    pub plan: String,
    /// Whether the scope's owner released it.
    pub released: bool,
    /// How many retirements it holds.
    pub retirements: u32,
    /// The plan's [`RunPlan::digest`].
    pub digest: String,
}

#[derive(Deserialize)]
struct WaitingRow {
    run_id: String,
    state: String,
    retirements: u32,
    plan_digest: String,
}

#[derive(Deserialize)]
struct PlanRow {
    run_id: String,
    worker: String,
    plan_digest: String,
    state: String,
    retirements: u32,
    creations: u32,
}

/// Open a run, or record it held, by one statement (B-11, FR-008).
///
/// Innermost first: what the window already holds (each retirement made in
/// it, and what every open run still reserves), the worker's own live
/// outputs, and a release waiting for exactly this plan; then the allowance
/// both limits leave; then the verdict. A worker that is off yields no row.
const BEGIN_SQL: &str = "INSERT INTO curation_run
    (run_id, scope_id, worker, state, hold_reason, plan_digest, partial, planned_retirements,
     planned_creations, window_used, valve_limit, live_outputs, released_plan, started, finished)
SELECT ?3, ?1, ?2, CASE WHEN hold IS NULL THEN 'running' ELSE 'held' END, hold, ?4, ?5, ?6, ?7,
       used, allowed, live, released, ?8, CASE WHEN hold IS NULL THEN NULL ELSE ?8 END
FROM (
    SELECT used, live, allowed, released, CASE
        WHEN released IS NOT NULL THEN NULL
        WHEN ?9 = 1 THEN 'empty_result'
        WHEN ?6 = 0 THEN NULL
        WHEN used + ?6 > retirement_limit THEN 'retirement_limit'
        WHEN used + ?6 > allowed THEN 'retirement_share'
    END AS hold
    FROM (
        SELECT used, live, released, retirement_limit,
               min(retirement_limit, max(share_floor, live * share_percent / 100)) AS allowed
        FROM (
            SELECT c.retirement_limit, c.share_floor, c.share_percent,
                (SELECT COUNT(*) FROM curation_action a
                 WHERE a.scope_id = ?1 AND a.worker = ?2 AND a.retires = 1
                   AND a.at > ?8 - c.window_secs)
                + (SELECT COALESCE(SUM(r.planned_retirements - r.retired), 0) FROM curation_run r
                   WHERE r.scope_id = ?1 AND r.worker = ?2 AND r.state = 'running') AS used,
                (SELECT COUNT(DISTINCT a.subject) FROM curation_action a
                 WHERE a.scope_id = ?1 AND a.worker = ?2 AND a.action = 'create' AND (
                    (a.subject_kind = 'memory' AND EXISTS (SELECT 1 FROM memory m
                        WHERE m.scope_id = ?1 AND m.id = a.subject AND m.status = 'active'))
                    OR (a.subject_kind = 'edge' AND EXISTS (SELECT 1 FROM edge e
                        WHERE e.scope_id = ?1 AND e.edge_id = a.subject AND e.status = 'active'))
                 )) AS live,
                (SELECT h.run_id FROM curation_held_plan h
                 WHERE h.scope_id = ?1 AND h.worker = ?2 AND h.plan_digest = ?4
                   AND h.state = 'released') AS released
            FROM curation_worker c
            WHERE c.scope_id = ?1 AND c.worker = ?2 AND c.enabled = 1
        )
    )
)";

const RUN_COLUMNS: &str = "run_id, worker, state, hold_reason, planned_retirements,
    planned_creations, window_used, valve_limit, live_outputs, released_plan, retired,
    created, started";

impl CurationRepo {
    /// Spend `units` of the scope's budget before doing the work they pay
    /// for (B-10). False means the period cannot afford them, or `run` is no
    /// longer running: nothing was spent and the run stops.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn spend(
        store: &StoreHandle,
        scope: &Scope,
        run: &str,
        units: u32,
        now: UnixSeconds,
    ) -> Result<bool, Error> {
        let scope_id = ScopeId::of(scope);
        let results = store
            .txn(vec![
                Statement::with_params(
                    "INSERT INTO curation_budget (scope_id, unit_limit, period_secs)
                     SELECT ?1, ?3, ?4 WHERE EXISTS (SELECT 1 FROM curation_run
                         WHERE scope_id = ?1 AND run_id = ?2 AND state = 'running')
                     ON CONFLICT DO NOTHING",
                    vec![
                        Value::from(&scope_id),
                        Value::from(run),
                        Value::from(DEFAULT_BUDGET_UNITS),
                        Value::from(DEFAULT_WINDOW_SECS),
                    ],
                ),
                Statement::with_params(
                    "UPDATE curation_budget SET
                         used = ?3 + CASE WHEN ?4 >= period_start + period_secs THEN 0 ELSE used END,
                         period_start = CASE WHEN ?4 >= period_start + period_secs
                             THEN ?4 ELSE period_start END
                     WHERE scope_id = ?1
                       AND ?3 + CASE WHEN ?4 >= period_start + period_secs THEN 0 ELSE used END
                           <= unit_limit
                       AND EXISTS (SELECT 1 FROM curation_run
                           WHERE scope_id = ?1 AND run_id = ?2 AND state = 'running')",
                    vec![
                        Value::from(&scope_id),
                        Value::from(run),
                        Value::from(units),
                        Value::Integer(seconds_to_sql(now)),
                    ],
                ),
            ])
            .await?;
        Ok(results
            .last()
            .is_some_and(|result| result.rows_affected == 1))
    }

    /// Ask to run `plan` (B-8, B-11 to B-13).
    ///
    /// The valve is judged inside the transaction that opens the run, over
    /// every run of this worker in the window. A plan that fails is recorded
    /// held with its counts and one open review item, unless the same plan
    /// already waits. A release of exactly this plan admits it once, and what
    /// it retires still counts against the window.
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] for a partial plan that retires, or an id that
    /// is not one; the store's error.
    pub async fn begin(
        store: &StoreHandle,
        scope: &Scope,
        plan: &RunPlan,
        now: UnixSeconds,
    ) -> Result<Admission, Error> {
        plan.validate()?;
        let planned = u32::try_from(plan.retirements.len())
            .map_err(|_| Error::Validation("a plan has too many retirements".to_owned()))?;
        let scope_id = ScopeId::of(scope);
        let run = format!("cur-{}", Uuid::now_v7().simple());
        let digest = plan.digest();
        let keys = || vec![Value::from(&scope_id), Value::from(run.as_str())];
        let mut review = keys();
        review.push(Value::from(format!("rvw-{}", Uuid::now_v7().simple())));
        store
            .txn(vec![
                Statement::with_params(
                    BEGIN_SQL,
                    vec![
                        Value::from(&scope_id),
                        Value::from(plan.worker.label()),
                        Value::from(run.as_str()),
                        Value::from(digest.as_str()),
                        Value::from(i64::from(plan.partial)),
                        Value::from(planned),
                        Value::from(plan.creations),
                        Value::Integer(seconds_to_sql(now)),
                        Value::from(i64::from(plan.unproven_empty)),
                    ],
                ),
                Statement::with_params(
                    "INSERT INTO curation_held_plan
                         (run_id, scope_id, worker, plan_digest, state, held)
                     SELECT run_id, scope_id, worker, plan_digest, 'open', started
                     FROM curation_run WHERE scope_id = ?1 AND run_id = ?2 AND state = 'held'
                     ON CONFLICT DO NOTHING",
                    keys(),
                ),
                Statement::with_params(
                    "INSERT INTO review_item (item_id, scope_id, kind, subject, created, state)
                     SELECT ?3, scope_id, 'held_run', run_id, held, 'open'
                     FROM curation_held_plan WHERE scope_id = ?1 AND run_id = ?2",
                    review,
                ),
                Statement::with_params(
                    "UPDATE curation_held_plan SET state = 'consumed', consumed_run = ?2
                     WHERE scope_id = ?1 AND state = 'released' AND run_id =
                         (SELECT released_plan FROM curation_run
                          WHERE scope_id = ?1 AND run_id = ?2)",
                    keys(),
                ),
            ])
            .await?;
        let Some(run) = Self::run(store, scope, &run).await? else {
            return Ok(Admission::Off);
        };
        if run.state != CurationState::Held {
            return Ok(Admission::Running(run));
        }
        #[derive(Deserialize)]
        struct Id {
            run_id: String,
        }
        // The plan may be released between the commit and this read, so any
        // plan not yet consumed answers.
        let waiting: Vec<Id> = store
            .query_consistent(
                "SELECT run_id FROM curation_held_plan
                 WHERE scope_id = ?1 AND worker = ?2 AND plan_digest = ?3
                   AND state <> 'consumed'",
                vec![
                    Value::from(&scope_id),
                    Value::from(plan.worker.label()),
                    Value::from(digest),
                ],
            )
            .await?;
        let plan = waiting
            .into_iter()
            .next()
            .map_or_else(|| run.id.clone(), |id| id.run_id);
        Ok(Admission::Held { run, plan })
    }

    /// The newest held plan of `worker` that no run has used yet, still open or
    /// already released. A worker asks for it again and plans nothing else
    /// meanwhile (D-17).
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn waiting(
        store: &StoreHandle,
        scope: &Scope,
        worker: Worker,
    ) -> Result<Option<WaitingPlan>, Error> {
        let rows: Vec<WaitingRow> = store
            .query_consistent(
                "SELECT h.run_id, h.state, h.plan_digest, r.planned_retirements AS retirements
                 FROM curation_held_plan h
                 JOIN curation_run r ON r.scope_id = h.scope_id AND r.run_id = h.run_id
                 WHERE h.scope_id = ?1 AND h.worker = ?2 AND h.state <> 'consumed'
                 ORDER BY h.held DESC, h.run_id DESC LIMIT 1",
                vec![
                    Value::from(&ScopeId::of(scope)),
                    Value::from(worker.label()),
                ],
            )
            .await?;
        Ok(rows.into_iter().next().map(|row| WaitingPlan {
            released: row.state == "released",
            plan: row.run_id,
            retirements: row.retirements,
            digest: row.plan_digest,
        }))
    }

    /// Withdraw a held plan its worker would no longer make, and its review
    /// item with it (D-17). One that was released or used meanwhile stays.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn withdraw(
        store: &StoreHandle,
        scope: &Scope,
        plan: &str,
        now: UnixSeconds,
    ) -> Result<(), Error> {
        let scope_id = ScopeId::of(scope);
        store
            .txn(vec![
                Statement::with_params(
                    "UPDATE review_item SET state = 'withdrawn', resolved_at = ?3
                     WHERE scope_id = ?1 AND kind = 'held_run' AND subject = ?2 AND state = 'open'
                       AND EXISTS (SELECT 1 FROM curation_held_plan
                           WHERE scope_id = ?1 AND run_id = ?2 AND state = 'open')",
                    vec![
                        Value::from(&scope_id),
                        Value::from(plan),
                        Value::Integer(seconds_to_sql(now)),
                    ],
                ),
                Statement::with_params(
                    "DELETE FROM curation_held_plan
                     WHERE scope_id = ?1 AND run_id = ?2 AND state = 'open'",
                    vec![Value::from(&scope_id), Value::from(plan)],
                ),
            ])
            .await?;
        Ok(())
    }

    /// One run of the scope.
    ///
    /// # Errors
    ///
    /// The store's error, or [`Error::Integrity`] for an unknown label.
    pub async fn run(
        store: &StoreHandle,
        scope: &Scope,
        run: &str,
    ) -> Result<Option<CurationRun>, Error> {
        let rows: Vec<RunRow> = store
            .query_consistent(
                format!(
                    "SELECT {RUN_COLUMNS} FROM curation_run WHERE scope_id = ?1 AND run_id = ?2"
                ),
                vec![Value::from(&ScopeId::of(scope)), Value::from(run)],
            )
            .await?;
        rows.into_iter()
            .next()
            .map(CurationRun::try_from)
            .transpose()
    }

    /// The scope's latest runs, newest first, at most `limit`.
    ///
    /// # Errors
    ///
    /// As [`Self::run`].
    pub async fn latest_runs(
        store: &StoreHandle,
        scope: &Scope,
        limit: u32,
    ) -> Result<Vec<CurationRun>, Error> {
        let rows: Vec<RunRow> = store
            .query_consistent(
                format!(
                    "SELECT {RUN_COLUMNS} FROM curation_run WHERE scope_id = ?1
                     ORDER BY started DESC, run_id DESC LIMIT ?2"
                ),
                vec![Value::from(&ScopeId::of(scope)), Value::from(limit)],
            )
            .await?;
        rows.into_iter().map(CurationRun::try_from).collect()
    }

    /// The runs of `worker` still open, oldest first, at most 100: what a
    /// new lease holder resumes or fails, since each still reserves its plan.
    ///
    /// # Errors
    ///
    /// As [`Self::run`].
    pub async fn open_runs(
        store: &StoreHandle,
        scope: &Scope,
        worker: Worker,
    ) -> Result<Vec<CurationRun>, Error> {
        let rows: Vec<RunRow> = store
            .query_consistent(
                format!(
                    "SELECT {RUN_COLUMNS} FROM curation_run
                     WHERE scope_id = ?1 AND worker = ?2 AND state = 'running'
                     ORDER BY started, run_id LIMIT 100"
                ),
                vec![
                    Value::from(&ScopeId::of(scope)),
                    Value::from(worker.label()),
                ],
            )
            .await?;
        rows.into_iter().map(CurationRun::try_from).collect()
    }

    /// Stage the record of one change beside the change itself (B-7).
    ///
    /// The transaction aborts, and the change with it, when the run is not
    /// running, when a retirement or a creation goes past the number it was
    /// admitted with, or when the run already recorded this change.
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] for a value that is not an id or a label, or a
    /// prior status missing or given where it does not belong.
    pub fn stage_action(
        txn: &mut TxnBuilder,
        scope: &Scope,
        run: &str,
        action: &RunAction,
        now: UnixSeconds,
    ) -> Result<(), Error> {
        check_id(&action.subject)?;
        for mark in action.prior.iter().chain([&action.new]) {
            check_label(&mark.status)?;
            mark.by.as_deref().map_or(Ok(()), check_id)?;
        }
        if (action.action == ActionKind::Create) != action.prior.is_none() {
            return Err(Error::Validation(
                "every action but a creation records a prior status".to_owned(),
            ));
        }
        let scope_id = ScopeId::of(scope);
        let retires = i64::from(action.action.retires());
        let creates = i64::from(action.action == ActionKind::Create);
        let prior = action.prior.as_ref();
        // A run that may not act yields no worker, which NOT NULL refuses.
        txn.push(Statement::with_params(
            "INSERT INTO curation_action (run_id, scope_id, worker, action, subject_kind, subject,
                 prior_status, prior_by, new_status, new_by, retires, at)
             VALUES (?2, ?1, (SELECT worker FROM curation_run
                     WHERE scope_id = ?1 AND run_id = ?2 AND state = 'running'
                       AND retired + ?10 <= planned_retirements
                       AND created + ?12 <= planned_creations),
                 ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            vec![
                Value::from(&scope_id),
                Value::from(run),
                Value::from(action.action.label()),
                Value::from(action.subject_kind.label()),
                Value::from(action.subject.as_str()),
                Value::from(prior.map(|mark| mark.status.as_str())),
                Value::from(prior.and_then(|mark| mark.by.as_deref())),
                Value::from(action.new.status.as_str()),
                Value::from(action.new.by.as_deref()),
                Value::Integer(retires),
                Value::Integer(seconds_to_sql(now)),
                Value::Integer(creates),
            ],
        ));
        txn.push(Statement::with_params(
            "UPDATE curation_run SET retired = retired + ?3, created = created + ?4
             WHERE scope_id = ?1 AND run_id = ?2",
            vec![
                Value::from(&scope_id),
                Value::from(run),
                Value::Integer(retires),
                Value::Integer(creates),
            ],
        ));
        Ok(())
    }

    /// A page of what a run did, in order, after position `after`, at most
    /// [`MAX_ACTION_ROWS`] (B-7).
    ///
    /// # Errors
    ///
    /// The store's error, or [`Error::Integrity`] for an unknown label.
    pub async fn actions(
        store: &StoreHandle,
        scope: &Scope,
        run: &str,
        after: i64,
    ) -> Result<Vec<RecordedAction>, Error> {
        let rows: Vec<ActionRow> = store
            .query_consistent(
                "SELECT seq, action, subject_kind, subject, prior_status, prior_by, new_status,
                        new_by
                 FROM curation_action WHERE scope_id = ?1 AND run_id = ?2 AND seq > ?3
                 ORDER BY seq LIMIT ?4",
                vec![
                    Value::from(&ScopeId::of(scope)),
                    Value::from(run),
                    Value::Integer(after),
                    Value::from(MAX_ACTION_ROWS),
                ],
            )
            .await?;
        rows.into_iter()
            .map(|row| {
                Ok(RecordedAction {
                    seq: row.seq,
                    action: RunAction {
                        action: ActionKind::read(&row.action)?,
                        subject_kind: SubjectKind::read(&row.subject_kind)?,
                        subject: row.subject,
                        prior: row.prior_status.map(|status| Mark {
                            status,
                            by: row.prior_by,
                        }),
                        new: Mark {
                            status: row.new_status,
                            by: row.new_by,
                        },
                    },
                })
            })
            .collect()
    }

    /// Mark an open run partial: from here it retires nothing more and gives
    /// back the retirements it had reserved. It may still create what it
    /// produced, up to the number it planned (B-13).
    ///
    /// # Errors
    ///
    /// [`Error::Conflict`] when the run is not running; the store's error.
    pub async fn mark_partial(store: &StoreHandle, scope: &Scope, run: &str) -> Result<(), Error> {
        Self::update_open(
            store,
            "UPDATE curation_run SET partial = 1, planned_retirements = retired
             WHERE scope_id = ?1 AND run_id = ?2 AND state = 'running'",
            vec![Value::from(&ScopeId::of(scope)), Value::from(run)],
        )
        .await
    }

    /// Close an open run. What it did not retire stops counting against the
    /// valve; what it did counts until the window passes.
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] for a state that is not an ending;
    /// [`Error::Conflict`] when the run is not running; the store's error.
    pub async fn finish(
        store: &StoreHandle,
        scope: &Scope,
        run: &str,
        state: CurationState,
        now: UnixSeconds,
    ) -> Result<(), Error> {
        if matches!(state, CurationState::Running | CurationState::Held) {
            return Err(Error::Validation(format!(
                "a run does not finish as {}",
                state.label()
            )));
        }
        Self::update_open(
            store,
            "UPDATE curation_run SET state = ?3, finished = ?4
             WHERE scope_id = ?1 AND run_id = ?2 AND state = 'running'",
            vec![
                Value::from(&ScopeId::of(scope)),
                Value::from(run),
                Value::from(state.label()),
                Value::Integer(seconds_to_sql(now)),
            ],
        )
        .await
    }

    async fn update_open(
        store: &StoreHandle,
        sql: &'static str,
        params: Vec<Value>,
    ) -> Result<(), Error> {
        let results = store.txn(vec![Statement::with_params(sql, params)]).await?;
        if results
            .first()
            .is_none_or(|result| result.rows_affected == 0)
        {
            return Err(Error::Conflict(
                "the curation run is not running".to_owned(),
            ));
        }
        Ok(())
    }

    /// Release the held plan `plan`, once, as the scope's owner (B-11).
    ///
    /// The Decision, the release and the close of the review item commit
    /// together. The valve is unchanged: the next [`Self::begin`] of exactly
    /// this plan is admitted, and no other.
    ///
    /// # Errors
    ///
    /// [`Error::Unauthorized`] when `by` does not own the scope;
    /// [`Error::NotFound`] when the scope holds no such plan;
    /// [`Error::Conflict`] when it is not open; the store's error.
    pub async fn release(
        store: &StoreHandle,
        scope: &Scope,
        plan: &str,
        by: &Sub,
        now: UnixSeconds,
    ) -> Result<DecisionId, Error> {
        if *by != scope.owner {
            return Err(Error::Unauthorized(
                "only the scope's owner releases a held plan".to_owned(),
            ));
        }
        let scope_id = ScopeId::of(scope);
        let rows: Vec<PlanRow> = store
            .query_consistent(
                "SELECT h.run_id, h.worker, h.plan_digest, h.state,
                        r.planned_retirements AS retirements, r.planned_creations AS creations
                 FROM curation_held_plan h
                 JOIN curation_run r ON r.scope_id = h.scope_id AND r.run_id = h.run_id
                 WHERE h.scope_id = ?1 AND h.run_id = ?2",
                vec![Value::from(&scope_id), Value::from(plan)],
            )
            .await?;
        let held = rows
            .into_iter()
            .next()
            .ok_or_else(|| Error::NotFound(format!("held plan {plan} is not in this scope")))?;
        if held.state != "open" {
            return Err(Error::Conflict(format!(
                "held plan {plan} was already released"
            )));
        }
        let id = DecisionId::new(format!("{KIND_RELEASE}-{}", held.run_id));
        let decision = Decision::new(
            id.clone(),
            DecisionKind::new(KIND_RELEASE),
            by.clone(),
            Outcome::Allow,
            "a held curation plan was released once",
        )
        .with_payload(serde_json::json!({
            "scope": scope.to_string(),
            "reason_code": ReasonCode::CurationRelease.label(),
            "run": held.run_id,
            "worker": held.worker,
            "plan_digest": held.plan_digest,
            "retirements": held.retirements,
            "creations": held.creations,
        }));
        let at = seconds_to_sql(now);
        store
            .txn(vec![
                // Lost the race, to another release or an erasure: the NULL
                // scope aborts the transaction and its Decision.
                Statement::with_params(
                    "INSERT INTO curation_held_plan
                         (run_id, scope_id, worker, plan_digest, state, held)
                     SELECT ?2, NULL, '', '', 'open', 0
                     WHERE NOT EXISTS (SELECT 1 FROM curation_held_plan
                         WHERE scope_id = ?1 AND run_id = ?2 AND state = 'open')",
                    vec![Value::from(&scope_id), Value::from(plan)],
                ),
                DecisionOutbox::stage(scope, &decision, now)?,
                Statement::with_params(
                    "UPDATE curation_held_plan SET state = 'released', released_by = ?3,
                         released_at = ?4, decision_id = ?5
                     WHERE scope_id = ?1 AND run_id = ?2",
                    vec![
                        Value::from(&scope_id),
                        Value::from(plan),
                        Value::from(by.as_str()),
                        Value::Integer(at),
                        Value::from(id.as_str()),
                    ],
                ),
                Statement::with_params(
                    "UPDATE review_item SET state = 'resolved', resolved_by = ?3,
                         resolved_at = ?4, resolution = 'release', decision_id = ?5
                     WHERE scope_id = ?1 AND kind = 'held_run' AND subject = ?2
                       AND state = 'open'",
                    vec![
                        Value::from(&scope_id),
                        Value::from(plan),
                        Value::from(by.as_str()),
                        Value::Integer(at),
                        Value::from(id.as_str()),
                    ],
                ),
            ])
            .await?;
        Ok(id)
    }
}

/// Refuse anything that could be prose where an id belongs. The value is not
/// echoed, because it may be what must not be stored.
pub(crate) fn check_id(text: &str) -> Result<(), Error> {
    let legal = |byte: u8| byte.is_ascii_alphanumeric() || b"-_.:".contains(&byte);
    if (1..=128).contains(&text.len()) && text.bytes().all(legal) {
        return Ok(());
    }
    Err(Error::Validation(
        "a curation row names its subjects by id".to_owned(),
    ))
}
