//! Work claims (spec 035 B-2 to B-4, D-7): which agent holds a named piece of
//! work, and until when.
//!
//! A claim is a row, not a chassis lease. The lease only makes contenders for
//! one key take turns; what holds is the transaction over the row. The claim
//! token changes when the claim passes to somebody, so a holder that slept past
//! its end is told apart from the next one.
//!
//! A claim is free text that agents agree on, so it may hold content: it never
//! enters a Decision, and it goes with the scope when the scope is erased.

use aicortex_types::{ActorId, Scope};
use rahi_store::{Migration, Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, UnixSeconds};
use serde::Deserialize;

use crate::ScopeId;

/// The schema version of `work_claim`.
pub const VERSION: u32 = crate::curation_tables::REVIEW_KINDS_VERSION + 1;

/// The longest claim key, in bytes.
pub const MAX_KEY_BYTES: usize = 200;

/// The shortest and the longest a claim runs before it is renewed, in seconds.
pub const CLAIM_SECS: std::ops::RangeInclusive<u32> = 10..=3_600;

/// How many claims a scope may have running at once (B-8).
pub const MAX_ACTIVE: u32 = 100;

/// How many ended claims a scope keeps, newest first. Beyond it a runaway agent
/// would grow the table with keys nobody asks for again (B-8).
pub const MAX_ENDED: u32 = 1_000;

/// The seconds between two renewals of one claim (B-8).
pub const RENEW_EVERY_SECS: u32 = 5;

/// Create `work_claim`.
///
/// Not declared additive (spec 046 B-2): an older binary would erase a scope
/// and leave its claims.
#[must_use]
pub fn migration() -> Migration {
    Migration::new(
        VERSION,
        "aicortex work claims",
        "CREATE TABLE work_claim (
            scope_id TEXT NOT NULL,
            claim_key TEXT NOT NULL,
            holder TEXT NOT NULL,
            token INTEGER NOT NULL CHECK (token > 0),
            expires INTEGER NOT NULL,
            renewed INTEGER NOT NULL,
            PRIMARY KEY (scope_id, claim_key)
        );
        CREATE INDEX work_claim_expires ON work_claim (scope_id, expires);",
    )
}

/// One claim, as its row says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkClaim {
    /// The name of the work, which the agents agree on.
    pub key: String,
    /// The agent that holds it.
    pub holder: ActorId,
    /// The claim token: larger with every holder, and the same after a renewal.
    pub token: i64,
    /// The first second it no longer holds.
    pub expires: UnixSeconds,
    /// When it was taken or last renewed.
    pub renewed: UnixSeconds,
}

/// What came of asking for a claim.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Take {
    /// The caller holds it now.
    Taken(WorkClaim),
    /// Somebody holds it, perhaps the caller itself.
    Held(WorkClaim),
    /// The scope has [`MAX_ACTIVE`] claims running.
    Full,
}

/// What came of a renewal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Renewal {
    /// It runs until its new end, under the token it had.
    Renewed(WorkClaim),
    /// The caller does not hold it: it ended, or passed to somebody.
    Lost,
    /// It was taken or renewed less than [`RENEW_EVERY_SECS`] ago.
    TooSoon,
}

#[derive(Deserialize)]
struct Row {
    claim_key: String,
    holder: String,
    token: i64,
    expires: i64,
    renewed: i64,
}

impl TryFrom<Row> for WorkClaim {
    type Error = Error;

    fn try_from(row: Row) -> Result<Self, Error> {
        let at = |seconds: i64| {
            u64::try_from(seconds)
                .map(UnixSeconds::new)
                .map_err(|_| Error::Integrity("a work claim holds a time before 1970".to_owned()))
        };
        Ok(Self {
            holder: ActorId::new(row.holder)
                .map_err(|_| Error::Integrity("a work claim names no holder".to_owned()))?,
            token: row.token,
            expires: at(row.expires)?,
            renewed: at(row.renewed)?,
            key: row.claim_key,
        })
    }
}

/// Take a key that nobody holds. `?6` is the token it had, or zero, so a row
/// that changed since it was read is left alone.
///
/// A key without a row starts at the time of day. No key changes hands twice in
/// one second, so that is above every token the key ever had, also when its row
/// was dropped or erased since.
const TAKE_SQL: &str =
    "INSERT INTO work_claim (scope_id, claim_key, holder, token, expires, renewed)
    SELECT ?1, ?2, ?3, ?5, ?4, ?5
    WHERE (SELECT COUNT(*) FROM work_claim WHERE scope_id = ?1 AND expires > ?5) < ?7
    ON CONFLICT (scope_id, claim_key) DO UPDATE SET
        holder = excluded.holder, token = work_claim.token + 1,
        expires = excluded.expires, renewed = excluded.renewed
    WHERE work_claim.token = ?6 AND work_claim.expires <= ?5 AND work_claim.renewed < ?5";

/// Drop the ended claims beyond [`MAX_ENDED`], those that ended first.
const TRIM_SQL: &str = "DELETE FROM work_claim WHERE scope_id = ?1 AND claim_key IN (
    SELECT claim_key FROM work_claim WHERE scope_id = ?1 AND expires <= ?2
    ORDER BY expires DESC, claim_key LIMIT -1 OFFSET ?3)";

/// The repository of a scope's work claims.
#[derive(Clone, Copy, Debug, Default)]
pub struct WorkClaimRepo;

impl WorkClaimRepo {
    /// Take the claim `key` for `holder`, for `secs` from `now` (B-2).
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] for a key or a duration out of bounds;
    /// [`Error::Conflict`] when another change of the key came between; the
    /// store's error.
    pub async fn take(
        store: &StoreHandle,
        scope: &Scope,
        key: &str,
        holder: &ActorId,
        secs: u32,
        now: UnixSeconds,
    ) -> Result<Take, Error> {
        check(key, Some(secs))?;
        let scope_id = ScopeId::of(scope);
        let lease = store.lease(&lease_key(&scope_id, key)).await?;
        let taken = take(store, &scope_id, key, holder, secs, now).await;
        lease.release().await;
        taken
    }

    /// Let the claim `key` run for `secs` from `now`, under the token it has
    /// (B-2, FR-006).
    ///
    /// # Errors
    ///
    /// As [`WorkClaimRepo::take`].
    pub async fn renew(
        store: &StoreHandle,
        scope: &Scope,
        key: &str,
        (holder, token): (&ActorId, i64),
        secs: u32,
        now: UnixSeconds,
    ) -> Result<Renewal, Error> {
        check(key, Some(secs))?;
        let scope_id = ScopeId::of(scope);
        let lease = store.lease(&lease_key(&scope_id, key)).await?;
        let renewed = renew(store, &scope_id, key, (holder, token), secs, now).await;
        lease.release().await;
        renewed
    }

    /// End the claim `key` now. `false` when the caller does not hold it.
    ///
    /// # Errors
    ///
    /// As [`WorkClaimRepo::take`].
    pub async fn release(
        store: &StoreHandle,
        scope: &Scope,
        key: &str,
        (holder, token): (&ActorId, i64),
        now: UnixSeconds,
    ) -> Result<bool, Error> {
        check(key, None)?;
        let scope_id = ScopeId::of(scope);
        let lease = store.lease(&lease_key(&scope_id, key)).await?;
        // The row stays, so the next holder's token is above this one.
        let ended = change(
            store,
            "UPDATE work_claim SET expires = ?5
             WHERE scope_id = ?1 AND claim_key = ?2 AND holder = ?3 AND token = ?4
               AND expires > ?5",
            vec![
                Value::from(&scope_id),
                Value::from(key),
                Value::from(holder.as_str()),
                Value::Integer(token),
                Value::Integer(seconds(now)?),
            ],
        )
        .await;
        lease.release().await;
        ended
    }

    /// The claims running at `now`, by key (B-4).
    ///
    /// # Errors
    ///
    /// The store's error; [`Error::Integrity`] for a row that does not read.
    pub async fn active(
        store: &StoreHandle,
        scope: &Scope,
        now: UnixSeconds,
    ) -> Result<Vec<WorkClaim>, Error> {
        let rows: Vec<Row> = store
            .query_consistent(
                "SELECT claim_key, holder, token, expires, renewed FROM work_claim
                 WHERE scope_id = ?1 AND expires > ?2 ORDER BY claim_key LIMIT ?3",
                vec![
                    Value::from(&ScopeId::of(scope)),
                    Value::Integer(seconds(now)?),
                    Value::from(MAX_ACTIVE),
                ],
            )
            .await?;
        rows.into_iter().map(WorkClaim::try_from).collect()
    }

    /// Who took or renewed a claim, or wrote a note that is still there, after
    /// `since`, and when each last did (B-1). Latest first, at most
    /// [`MAX_ACTIVE`].
    ///
    /// # Errors
    ///
    /// The store's error; [`Error::Integrity`] for a row that does not read.
    pub async fn agents(
        store: &StoreHandle,
        scope: &Scope,
        since: UnixSeconds,
    ) -> Result<Vec<(String, UnixSeconds)>, Error> {
        #[derive(Deserialize)]
        struct Seen {
            agent: String,
            last: i64,
        }
        let rows: Vec<Seen> = store
            .query_consistent(
                "SELECT agent, MAX(at) AS last FROM (
                     SELECT holder AS agent, renewed AS at FROM work_claim
                     WHERE scope_id = ?1 AND renewed > ?2
                     UNION ALL
                     SELECT json_extract(document, '$.actor.id'), posted FROM working_memory
                     WHERE scope_id = ?1 AND posted > ?2)
                 GROUP BY agent ORDER BY last DESC, agent LIMIT ?3",
                vec![
                    Value::from(&ScopeId::of(scope)),
                    Value::Integer(seconds(since)?),
                    Value::from(MAX_ACTIVE),
                ],
            )
            .await?;
        rows.into_iter()
            .map(|row| {
                let last = u64::try_from(row.last)
                    .map_err(|_| Error::Integrity("an agent was active before 1970".to_owned()))?;
                Ok((row.agent, UnixSeconds::new(last)))
            })
            .collect()
    }

    /// Stage that the transaction commits only while `holder` holds the claim
    /// `key` under `token` at `now` (B-3).
    ///
    /// Otherwise it inserts a row without a token. The column is
    /// `token INTEGER NOT NULL`, so the store refuses the row and with it the
    /// whole transaction, whatever else is in it.
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] for a key out of bounds or a time the store cannot
    /// hold.
    pub fn stage_guard(
        txn: &mut TxnBuilder,
        scope: &Scope,
        key: &str,
        (holder, token): (&ActorId, i64),
        now: UnixSeconds,
    ) -> Result<(), Error> {
        check(key, None)?;
        txn.push(Statement::with_params(
            "INSERT INTO work_claim (scope_id, claim_key, holder, token, expires, renewed)
             SELECT ?1, ?2, ?3, NULL, 0, 0 WHERE NOT EXISTS (
                 SELECT 1 FROM work_claim WHERE scope_id = ?1 AND claim_key = ?2
                     AND holder = ?3 AND token = ?4 AND expires > ?5)",
            vec![
                Value::from(&ScopeId::of(scope)),
                Value::from(key),
                Value::from(holder.as_str()),
                Value::Integer(token),
                Value::Integer(seconds(now)?),
            ],
        ));
        Ok(())
    }
}

async fn take(
    store: &StoreHandle,
    scope_id: &ScopeId,
    key: &str,
    holder: &ActorId,
    secs: u32,
    now: UnixSeconds,
) -> Result<Take, Error> {
    let prior = read(store, scope_id, key).await?;
    if let Some(prior) = &prior
        && prior.expires > now
    {
        return Ok(Take::Held(prior.clone()));
    }
    let at = seconds(now)?;
    let taken = change(
        store,
        TAKE_SQL,
        vec![
            Value::from(scope_id),
            Value::from(key),
            Value::from(holder.as_str()),
            Value::Integer(at.saturating_add(i64::from(secs))),
            Value::Integer(at),
            Value::Integer(prior.map_or(0, |claim| claim.token)),
            Value::from(MAX_ACTIVE),
        ],
    )
    .await?;
    let claim = read(store, scope_id, key).await?;
    if !taken {
        return match claim {
            Some(claim) if claim.expires > now => Ok(Take::Held(claim)),
            // It ended in this very second, and passes on in the next.
            Some(claim) if claim.renewed >= now => Err(changed()),
            _ => Ok(Take::Full),
        };
    }
    store
        .txn(vec![Statement::with_params(
            TRIM_SQL,
            vec![
                Value::from(scope_id),
                Value::Integer(at),
                Value::from(MAX_ENDED),
            ],
        )])
        .await?;
    claim
        .filter(|claim| claim.holder == *holder && claim.renewed == now)
        .map(Take::Taken)
        .ok_or_else(changed)
}

async fn renew(
    store: &StoreHandle,
    scope_id: &ScopeId,
    key: &str,
    (holder, token): (&ActorId, i64),
    secs: u32,
    now: UnixSeconds,
) -> Result<Renewal, Error> {
    let at = seconds(now)?;
    let renewed = change(
        store,
        "UPDATE work_claim SET expires = ?6, renewed = ?5
         WHERE scope_id = ?1 AND claim_key = ?2 AND holder = ?3 AND token = ?4
           AND expires > ?5 AND renewed <= ?5 - ?7",
        vec![
            Value::from(scope_id),
            Value::from(key),
            Value::from(holder.as_str()),
            Value::Integer(token),
            Value::Integer(at),
            Value::Integer(at.saturating_add(i64::from(secs))),
            Value::from(RENEW_EVERY_SECS),
        ],
    )
    .await?;
    let held = read(store, scope_id, key)
        .await?
        .filter(|claim| claim.holder == *holder && claim.token == token && claim.expires > now);
    Ok(match held {
        None => Renewal::Lost,
        Some(claim) if renewed => Renewal::Renewed(claim),
        Some(_) => Renewal::TooSoon,
    })
}

/// Run one statement, and say whether it changed a row.
async fn change(store: &StoreHandle, sql: &'static str, with: Vec<Value>) -> Result<bool, Error> {
    let results = store.txn(vec![Statement::with_params(sql, with)]).await?;
    Ok(results
        .first()
        .is_some_and(|result| result.rows_affected == 1))
}

async fn read(
    store: &StoreHandle,
    scope_id: &ScopeId,
    key: &str,
) -> Result<Option<WorkClaim>, Error> {
    let rows: Vec<Row> = store
        .query_consistent(
            "SELECT claim_key, holder, token, expires, renewed FROM work_claim
             WHERE scope_id = ?1 AND claim_key = ?2",
            vec![Value::from(scope_id), Value::from(key)],
        )
        .await?;
    rows.into_iter().next().map(WorkClaim::try_from).transpose()
}

/// Remove a scope's claims (scope erasure, 014 B-9).
pub fn stage_scope_erasure(txn: &mut TxnBuilder, scope_id: &str) {
    txn.push(Statement::with_params(
        "DELETE FROM work_claim WHERE scope_id = ?1",
        vec![Value::from(scope_id)],
    ));
}

/// The key travels as a digest, because the lease's name is the chassis's to
/// store and log, and a claim key may hold content.
fn lease_key(scope_id: &ScopeId, key: &str) -> String {
    let digest = blake3::hash(key.as_bytes()).to_hex();
    format!("aicortex.claim.{scope_id}.{digest}")
}

fn changed() -> Error {
    Error::Conflict("the claim changed while it was asked for; ask again".to_owned())
}

fn check(key: &str, secs: Option<u32>) -> Result<(), Error> {
    if key.trim() != key || key.is_empty() || key.len() > MAX_KEY_BYTES {
        return Err(Error::Validation(format!(
            "a claim key is 1 to {MAX_KEY_BYTES} bytes without space around it"
        )));
    }
    if key.chars().any(char::is_control) {
        return Err(Error::Validation(
            "a claim key holds no control character".to_owned(),
        ));
    }
    if secs.is_some_and(|secs| !CLAIM_SECS.contains(&secs)) {
        return Err(Error::Validation(format!(
            "a claim runs for {} to {} seconds",
            CLAIM_SECS.start(),
            CLAIM_SECS.end()
        )));
    }
    Ok(())
}

fn seconds(at: UnixSeconds) -> Result<i64, Error> {
    i64::try_from(at.get())
        .map_err(|_| Error::Validation("a time is beyond what the store holds".to_owned()))
}
