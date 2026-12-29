//! Wakeups for what nobody fetched yet (spec 045 B-4, D-29).
//!
//! A consumer polls, so a delivery is not sent again: its recipients are woken
//! again, later each time, until somebody fetches it. After [`MAX_WAKEUPS`] it is
//! dead, which means only that nobody is woken for it any more. It can be read and
//! fetched as before, and the request stays open however old it is.

use std::collections::BTreeMap;
use std::num::NonZeroU32;

use rahi_store::{Envelope, Outbox, Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, Revision, UnixSeconds};
use serde::Deserialize;

use crate::coordination_repo::{WAKEUP_KIND, read_count};
use crate::scope_repo::seconds_to_sql;
use crate::{ReadStore, hex_digest};

/// How often the recipients of a delivery are woken again before it is dead.
pub const MAX_WAKEUPS: u32 = 12;
/// The first wait, which doubles each time.
pub const FIRST_WAIT: u64 = 60;
/// The longest wait, before up to a quarter is added to it.
pub const LONGEST_WAIT: u64 = 24 * 60 * 60;
/// The most deliveries that one pass looks at.
pub const WAKEUP_BATCH: u32 = 64;

/// The most deliveries that one request puts back.
pub const MAX_REQUEUED: u32 = 200;

/// What one pass did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WakeupPass {
    /// Scopes for which it staged a wakeup.
    pub woken: u64,
    /// Deliveries that are dead now.
    pub dead: u64,
    /// Whether there may be more to do now.
    pub more: bool,
}

/// Wakes recipients again.
#[derive(Clone, Copy, Debug, Default)]
pub struct CoordinationWakeups;

impl CoordinationWakeups {
    /// Wake the recipients of every delivery that is due, one wakeup a scope.
    ///
    /// Two passes at once may wake somebody twice, which does no harm. They do not
    /// count an attempt twice.
    ///
    /// # Errors
    ///
    /// The store's error. What was committed for the scopes before it stays.
    pub async fn pass(store: &StoreHandle, now: UnixSeconds) -> Result<WakeupPass, Error> {
        let rows: Vec<Due> = store
            .query_consistent(
                "SELECT d.scope_id, s.owner, h.epoch, h.seq, d.request_id, d.revision,
                     d.recipient, d.attempts, d.due,
                     r.work IN ('open', 'accepted', 'blocked', 'reported') AS open
                 FROM coordination_delivery d
                 JOIN scope s ON s.scope_id = d.scope_id
                 JOIN coordination_head h ON h.scope_id = d.scope_id
                 JOIN coordination_request r ON r.scope_id = d.scope_id
                     AND r.request_id = d.request_id AND r.revision = d.revision
                 WHERE d.due <= ?1 AND d.state = 'pending'
                 ORDER BY d.due, d.scope_id LIMIT ?2",
                vec![
                    Value::Integer(seconds_to_sql(now)),
                    Value::from(WAKEUP_BATCH),
                ],
            )
            .await?;
        let mut pass = WakeupPass {
            more: rows.len() >= usize::try_from(WAKEUP_BATCH).unwrap_or(usize::MAX),
            ..WakeupPass::default()
        };
        let mut scopes: BTreeMap<String, Vec<Due>> = BTreeMap::new();
        for row in rows {
            scopes.entry(row.scope_id.clone()).or_default().push(row);
        }
        for (scope, rows) in scopes {
            let Some(first) = rows.first() else { continue };
            let wakes = rows.iter().any(|row| row.next(now).wakes);
            let dead = rows.iter().filter(|row| row.next(now).dead).count();
            let mut txn = TxnBuilder::new();
            // Of a scope that was erased since, this inserts a row without an
            // epoch. The column refuses it, and with it the whole transaction.
            txn.push(Statement::with_params(
                "INSERT INTO coordination_head (scope_id, epoch, seq)
                 SELECT ?1, NULL, 0 WHERE NOT EXISTS (SELECT 1 FROM coordination_head
                     WHERE scope_id = ?1 AND epoch = ?2)",
                vec![
                    Value::from(scope.as_str()),
                    Value::from(first.epoch.as_str()),
                ],
            ));
            for row in &rows {
                txn.push(row.moved(now));
            }
            if wakes {
                Outbox::stage(
                    &mut txn,
                    &Envelope::new(
                        WAKEUP_KIND,
                        Some(first.owner.clone()),
                        scope.as_str(),
                        Revision::new(read_count(first.seq)?),
                    ),
                );
            }
            if let Err(error) = store.txn(txn.into_statements()).await {
                if same_epoch(store, &scope, &first.epoch).await? {
                    return Err(error);
                }
                continue;
            }
            pass.woken = pass.woken.saturating_add(u64::from(wakes));
            pass.dead = pass
                .dead
                .saturating_add(u64::try_from(dead).unwrap_or(u64::MAX));
        }
        Ok(pass)
    }

    /// Start over with the dead deliveries of a scope, or of one revision of a request in it, as
    /// far as the request is not closed. It takes [`MAX_REQUEUED`] at most and says how
    /// many it took. The next pass wakes their recipients. Who may do this is for the
    /// caller to decide.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn requeue(
        store: &StoreHandle,
        scope_id: &str,
        only: Option<(&str, NonZeroU32)>,
        now: UnixSeconds,
    ) -> Result<u64, Error> {
        let (request, revision) =
            only.map_or(("", 0), |(request, revision)| (request, revision.get()));
        let all = Statement::with_params(
            "UPDATE coordination_delivery SET dead = 0, attempts = 0, due = ?4
             WHERE scope_id = ?1 AND dead = 1
                 AND (request_id, revision, recipient) IN (
                     SELECT d.request_id, d.revision, d.recipient
                     FROM coordination_delivery d
                     JOIN coordination_request r ON r.scope_id = d.scope_id
                         AND r.request_id = d.request_id AND r.revision = d.revision
                     WHERE d.scope_id = ?1 AND d.dead = 1 AND d.state = 'pending'
                         AND r.work IN ('open', 'accepted', 'blocked', 'reported')
                         AND (?2 = '' OR (d.request_id = ?2 AND d.revision = ?3))
                     ORDER BY d.request_id, d.revision, d.recipient LIMIT ?5)",
            vec![
                Value::from(scope_id),
                Value::from(request),
                Value::from(revision),
                Value::Integer(seconds_to_sql(now)),
                Value::from(MAX_REQUEUED),
            ],
        );
        let done = store.txn(vec![all]).await?;
        let taken = done.first().map_or(0, |one| one.rows_affected);
        Ok(taken)
    }

    /// How many deliveries [`CoordinationWakeups::requeue`] could take in a scope.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn dead(store: &impl ReadStore, scope_id: &str) -> Result<u64, Error> {
        let rows: Vec<Dead> = store
            .query_consistent(
                "SELECT COUNT(*) AS dead FROM coordination_delivery d
                 JOIN coordination_request r ON r.scope_id = d.scope_id
                     AND r.request_id = d.request_id AND r.revision = d.revision
                 WHERE d.scope_id = ?1 AND d.dead = 1 AND d.state = 'pending'
                     AND r.work IN ('open', 'accepted', 'blocked', 'reported')",
                vec![Value::from(scope_id)],
            )
            .await?;
        rows.first().map_or(Ok(0), |row| read_count(row.dead))
    }
}

#[derive(Deserialize)]
struct Dead {
    dead: i64,
}

/// A delivery whose recipients are to be woken.
#[derive(Deserialize)]
struct Due {
    scope_id: String,
    owner: String,
    epoch: String,
    seq: i64,
    request_id: String,
    revision: i64,
    recipient: i64,
    attempts: u32,
    due: i64,
    open: i64,
}

/// What a pass makes of a delivery.
struct Next {
    wakes: bool,
    dead: bool,
    attempts: u32,
    due: Option<UnixSeconds>,
}

impl Due {
    fn next(&self, now: UnixSeconds) -> Next {
        let wakes = self.open == 1 && self.attempts < MAX_WAKEUPS;
        let attempts = self.attempts.saturating_add(u32::from(wakes));
        // By its own name, so that deliveries of one moment do not stay together
        // and a pass that is repeated decides the same.
        let name = format!(
            "{} {} {} {} {attempts}",
            self.scope_id, self.request_id, self.revision, self.recipient
        );
        Next {
            wakes,
            // A closed request wakes nobody, and is not dead either.
            dead: self.open == 1 && !wakes,
            attempts,
            due: wakes
                .then(|| UnixSeconds::new(now.get().saturating_add(wait_after(attempts, &name)))),
        }
    }

    fn moved(&self, now: UnixSeconds) -> Statement {
        let next = self.next(now);
        Statement::with_params(
            "UPDATE coordination_delivery SET attempts = ?5, due = ?6, dead = ?7
             WHERE scope_id = ?1 AND request_id = ?2 AND revision = ?3 AND recipient = ?4
                 AND state = 'pending' AND due = ?8 AND attempts = ?9",
            vec![
                Value::from(self.scope_id.as_str()),
                Value::from(self.request_id.as_str()),
                Value::Integer(self.revision),
                Value::Integer(self.recipient),
                Value::from(next.attempts),
                next.due
                    .map_or(Value::Null, |due| Value::Integer(seconds_to_sql(due))),
                Value::from(next.dead),
                Value::Integer(self.due),
                Value::from(self.attempts),
            ],
        )
    }
}

/// How long to wait after so many wakeups: twice as long each time, at most
/// [`LONGEST_WAIT`], and up to a quarter more by `name`.
fn wait_after(attempts: u32, name: &str) -> u64 {
    let wait = 2_u64
        .checked_pow(attempts)
        .and_then(|times| FIRST_WAIT.checked_mul(times))
        .map_or(LONGEST_WAIT, |wait| wait.min(LONGEST_WAIT));
    let digest = hex_digest(name.as_bytes());
    let part = digest
        .get(..2)
        .and_then(|digits| u64::from_str_radix(digits, 16).ok())
        .unwrap_or_default();
    wait.saturating_add(wait.saturating_mul(part) / 1024)
}

async fn same_epoch(store: &StoreHandle, scope: &str, epoch: &str) -> Result<bool, Error> {
    #[derive(Deserialize)]
    struct Row {
        epoch: String,
    }
    let sql = "SELECT epoch FROM coordination_head WHERE scope_id = ?1";
    let rows: Vec<Row> = store
        .query_consistent(sql, vec![Value::from(scope)])
        .await?;
    Ok(rows.first().is_some_and(|row| row.epoch == epoch))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_wait_is_longer_and_none_is_much_over_a_day() {
        let mut before = 0;
        for attempts in 0..64 {
            for name in ["a", "b", "c", "d"] {
                let wait = wait_after(attempts, name);
                let base = FIRST_WAIT
                    .saturating_mul(1 << attempts.min(20))
                    .min(LONGEST_WAIT);
                assert!(
                    (base..=base + base / 4).contains(&wait),
                    "{attempts}: {wait}"
                );
                if attempts <= 10 {
                    assert!(wait > before, "{attempts}: {wait} after {before}");
                }
            }
            before = FIRST_WAIT.saturating_mul(1 << attempts.min(20)) / 4 * 5;
        }
        assert_ne!(wait_after(9, "a"), wait_after(9, "b"));
    }
}
