//! The staleness pass (spec 034 B-5, D-7, D-21): memories of a kind that ages,
//! unchanged and unrecalled for a long time, become review items. It changes
//! no memory; what happens to one is a person's decision.

use std::collections::{BTreeMap, BTreeSet};

use aicortex_store::curation_runs::{CurationState, RunPlan};
use aicortex_store::curation_tables::Worker;
use aicortex_store::{CurationRepo, ScopeId};
use aicortex_types::{MemoryKind, Scope};
use rahi_store::{Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, UnixSeconds};
use serde::Deserialize;
use uuid::Uuid;

use crate::review::{ReviewKind, sql_seconds};
use crate::worker::{Pass, admit, end_abandoned, finish, lease_key};

/// The most memories one pass flags.
pub const STALE_BATCH: u32 = 100;

/// The kinds that age, the threshold that sets each one's period in days, and
/// its default (D-21). A threshold of 0 leaves the kind alone.
pub const PERIODS: [(MemoryKind, &str, i64); 2] = [
    (MemoryKind::Observation, "observation_stale_days", 180),
    (MemoryKind::Task, "task_stale_days", 90),
];

const DAY: i64 = 86_400;

/// Memories of one kind that nothing touched, recalled or answered for since
/// `?3`. No row unless a trace from before `?3` is still kept, which is what
/// says that traces cover the period (D-7).
const STALE_SQL: &str = "SELECT m.id AS id FROM memory m
    WHERE m.scope_id = ?1 AND m.status = 'active' AND m.kind = ?2 AND m.updated <= ?3
      AND EXISTS (SELECT 1 FROM recall_trace t
        WHERE t.scope_id = ?1 AND t.recorded_at <= ?3 AND t.expires_at > ?4)
      AND m.id NOT IN (SELECT json_extract(f.value, '$.memory_id')
        FROM recall_trace t, json_each(t.trace, '$.fused') f
        WHERE t.scope_id = ?1 AND t.recorded_at > ?3
          AND json_extract(f.value, '$.memory_id') IS NOT NULL)
      AND NOT EXISTS (SELECT 1 FROM review_item r
        WHERE r.scope_id = ?1 AND r.kind = 'stale_memory' AND r.subject = m.id
          AND (r.state = 'open' OR (r.state = 'resolved' AND r.resolved_at > ?3)))
    ORDER BY m.updated, m.id LIMIT ?5";

#[derive(Deserialize)]
struct IdRow {
    id: String,
}

/// Flag one bounded batch of the scope's stale memories at `now`, under the
/// expiry worker's configuration, lease and budget.
///
/// # Errors
///
/// [`Error::Conflict`] when another pass took the lease over; the store's
/// error otherwise.
pub async fn flag_stale(
    store: &StoreHandle,
    scope: &Scope,
    now: UnixSeconds,
) -> Result<Pass, Error> {
    let config = CurationRepo::config(store, scope, Worker::Expire).await?;
    if !config.enabled {
        return Ok(Pass::Off);
    }
    let lease = store
        .lease(&lease_key(&ScopeId::of(scope), Worker::Expire))
        .await?;
    let result = under_lease(store, scope, &config.thresholds, now).await;
    lease.release().await;
    result
}

async fn under_lease(
    store: &StoreHandle,
    scope: &Scope,
    thresholds: &BTreeMap<String, i64>,
    now: UnixSeconds,
) -> Result<Pass, Error> {
    end_abandoned(store, scope, Worker::Expire, now).await?;
    let scope_id = ScopeId::of(scope);
    let at = sql_seconds(now)?;
    let mut stale = Vec::new();
    for (kind, name, default) in PERIODS {
        let days = thresholds.get(name).copied().unwrap_or(default);
        let left = STALE_BATCH.saturating_sub(u32::try_from(stale.len()).unwrap_or(STALE_BATCH));
        if days <= 0 || left == 0 {
            continue;
        }
        let since = at.saturating_sub(days.saturating_mul(DAY));
        let rows: Vec<IdRow> = store
            .query_consistent(
                STALE_SQL,
                vec![
                    Value::from(&scope_id),
                    Value::from(kind.label()),
                    Value::Integer(since),
                    Value::Integer(at),
                    Value::from(left),
                ],
            )
            .await?;
        stale.extend(rows.into_iter().map(|row| (row.id, since)));
    }
    if stale.is_empty() {
        return Ok(Pass::Idle);
    }
    let units = u32::try_from(stale.len()).unwrap_or(STALE_BATCH);
    let plan = RunPlan {
        worker: Worker::Expire,
        retirements: BTreeSet::new(),
        creations: 0,
        partial: false,
        unproven_empty: false,
    };
    let run = match admit(store, scope, &plan, units, now).await? {
        Ok(run) => run,
        Err(pass) => return Ok(pass),
    };
    let mut txn = TxnBuilder::new();
    for (id, since) in &stale {
        // Only while the memory is as it was read and the run is open.
        txn.push(Statement::with_params(
            "INSERT INTO review_item (item_id, scope_id, kind, subject, created, state)
             SELECT ?2, ?1, ?3, m.id, ?4, 'open' FROM memory m
             WHERE m.scope_id = ?1 AND m.id = ?5 AND m.status = 'active' AND m.updated <= ?6
               AND EXISTS (SELECT 1 FROM curation_run
                   WHERE scope_id = ?1 AND run_id = ?7 AND state = 'running')
             ON CONFLICT DO NOTHING",
            vec![
                Value::from(&scope_id),
                Value::from(format!("rvw-{}", Uuid::now_v7().simple())),
                Value::from(ReviewKind::StaleMemory.label()),
                Value::Integer(at),
                Value::from(id.as_str()),
                Value::Integer(*since),
                Value::from(run.id.as_str()),
            ],
        ));
    }
    store.txn(txn.into_statements()).await?;
    finish(
        store,
        scope,
        &run,
        CurationState::Completed,
        units == STALE_BATCH,
        now,
    )
    .await
}
