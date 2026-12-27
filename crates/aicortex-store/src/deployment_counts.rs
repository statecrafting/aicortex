//! What a deployment holds, in counts (spec 043 B-5).
//!
//! The sum of one scoped read per scope, over the scope inventory and within a
//! time budget, as 015 D-28 does for the embedding queue. No scope, id or
//! content is in the result.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use rahi_store::Value;
use rahi_types::Error;
use serde::Deserialize;

use crate::{ReadStore, scope_keys_after};

/// Scopes listed at a time.
const SCOPE_PAGE: u32 = 128;

/// One scope's counts. Memories come from the maintained counters (012 B-6).
const COUNTS_SQL: &str = "SELECT 'memory' AS what, status AS label, SUM(count) AS count
        FROM scope_counter WHERE scope_id = ?1 GROUP BY status
    UNION ALL SELECT 'review', kind, COUNT(*)
        FROM review_item WHERE scope_id = ?1 AND state = 'open' GROUP BY kind
    UNION ALL SELECT 'run', state, COUNT(*)
        FROM curation_run WHERE scope_id = ?1 GROUP BY state";

#[derive(Debug, Deserialize)]
struct Row {
    what: String,
    label: String,
    count: i64,
}

/// Counts over every scope that was read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeploymentCounts {
    /// Memories, by status.
    pub memories: BTreeMap<String, u64>,
    /// Review items that wait for a person, by kind.
    pub reviews: BTreeMap<String, u64>,
    /// Curation runs on record, by state.
    pub runs: BTreeMap<String, u64>,
    /// Whether every scope was read. If not, each count is a lower bound.
    pub complete: bool,
}

impl DeploymentCounts {
    /// Read every scope, stopping between two scopes once `budget` is spent.
    ///
    /// # Errors
    ///
    /// The store's, or [`Error::Integrity`] for a negative count.
    pub async fn read(store: &impl ReadStore, budget: Duration) -> Result<Self, Error> {
        let started = Instant::now();
        let mut counts = Self {
            complete: true,
            ..Self::default()
        };
        let mut after: Option<String> = None;
        loop {
            let page = scope_keys_after(store, after.as_deref(), SCOPE_PAGE).await?;
            let Some(last) = page.last().cloned() else {
                return Ok(counts);
            };
            for scope_id in &page {
                if started.elapsed() >= budget {
                    counts.complete = false;
                    return Ok(counts);
                }
                counts.add(store, scope_id).await?;
            }
            after = Some(last);
        }
    }

    /// The counts of one scope.
    pub(crate) async fn of_scope(store: &impl ReadStore, scope_id: &str) -> Result<Self, Error> {
        let mut counts = Self {
            complete: true,
            ..Self::default()
        };
        counts.add(store, scope_id).await?;
        Ok(counts)
    }

    async fn add(&mut self, store: &impl ReadStore, scope_id: &str) -> Result<(), Error> {
        let rows: Vec<Row> = store.query(COUNTS_SQL, vec![Value::from(scope_id)]).await?;
        for row in rows {
            let count = u64::try_from(row.count)
                .map_err(|_| Error::Integrity(format!("a {} count is negative", row.what)))?;
            let counts = match row.what.as_str() {
                "memory" => &mut self.memories,
                "review" => &mut self.reviews,
                _ => &mut self.runs,
            };
            let total = counts.entry(row.label).or_default();
            *total = total.saturating_add(count);
        }
        Ok(())
    }
}
