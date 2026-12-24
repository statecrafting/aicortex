//! What a remote re-embedding pass was authorized to spend and what it has
//! spent (spec 049 B-4 to B-6).
//!
//! The table lives here, below the embed crate, for the reason the curation
//! tables do: the migration list is this crate's, and scope erasure, which is
//! also here, must reach it. `aicortex-embed` will own when a batch is
//! admitted and what its ceiling is.
//!
//! One table holds both kinds of row for one `(scope, model revision)`: the
//! authorization, whose batch id is empty, and one debit per admitted batch.
//! The spent amount is never stored. It is the sum of the debits, each at the
//! provider's report once there is one and at its ceiling until then, so it
//! survives a restart because the rows do, and a raise cannot reset it.
//!
//! Money is integer micro-units of the authorization's currency. Rows hold
//! amounts, a currency code and a batch id, never content.
//!
//! **The cap is enforced by the statement.** [`EmbeddingSpendRepo::admit`]
//! inserts a debit with one `INSERT ... SELECT` whose `WHERE` compares the
//! ceiling with what remains. The store applies statements one at a time, so
//! two admissions can never both be judged against the same remainder,
//! whatever node or worker sends them. No lock in this process is involved.
//!
//! The embedding worker admits and settles. An operator authorizes, through
//! [`EmbeddingSpendRepo::approve`], which stages the Decision of B-4 into [`EmbeddingSpendRepo::authorize`].

use aicortex_types::Scope;
use rahi_ledger::{Decision, DecisionId, DecisionKind, Outcome};
use rahi_store::{Migration, Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, Sub, UnixSeconds};
use serde::Deserialize;

use crate::scope_repo::{ScopeId, seconds_to_sql};
use crate::{DecisionOutbox, ReadStore, ReasonCode};

/// The schema version of `embedding_spend` (049 section 2).
pub const VERSION: u32 = crate::credential_repo::VERSION + 1;

/// Why work of a pass waits: its cap is reached (B-5). The class of the queue
/// attempt that put it back.
pub const CAP_REACHED: &str = "cap_reached";

/// Why work of a pass waits: no authorization in the provider's currency, or no
/// price to admit it at (B-4).
pub const NOT_AUTHORIZED: &str = "not_authorized";

/// The largest amount one cap, ceiling or report may be: a thousand million
/// units of a currency (049 D-10). It keeps the sum of a scope's debits
/// inside an integer column.
pub const MAX_SPEND_MICROS: u64 = 1_000_000_000_000_000;

/// The longest batch id stored, in bytes.
pub const MAX_BATCH_ID_BYTES: usize = 128;

/// The most overruns [`EmbeddingSpendRepo::overruns`] returns.
pub const MAX_OVERRUN_ROWS: u32 = 500;

/// Create `embedding_spend`.
///
/// Not declared additive (spec 046 B-2): an older binary would not remove a
/// scope's rows when it erases the scope, and would run a pass without
/// reading the cap.
#[must_use]
pub fn migration() -> Migration {
    Migration::new(
        VERSION,
        "aicortex re-embedding spend",
        "CREATE TABLE embedding_spend (
            scope_id TEXT NOT NULL,
            model_revision INTEGER NOT NULL CHECK (model_revision > 0),
            batch_id TEXT NOT NULL,
            authorized_micros INTEGER CHECK (authorized_micros > 0),
            currency TEXT,
            paused INTEGER CHECK (paused IN (0, 1)),
            ceiling_micros INTEGER CHECK (ceiling_micros >= 0),
            reported_micros INTEGER CHECK (reported_micros >= 0),
            settled INTEGER CHECK (settled IN (0, 1)),
            created INTEGER NOT NULL,
            updated INTEGER NOT NULL,
            PRIMARY KEY (scope_id, model_revision, batch_id),
            CHECK ((batch_id = '') = (authorized_micros IS NOT NULL)),
            CHECK ((batch_id = '') = (currency IS NOT NULL)),
            CHECK ((batch_id = '') = (paused IS NOT NULL)),
            CHECK ((batch_id <> '') = (ceiling_micros IS NOT NULL)),
            CHECK ((batch_id <> '') = (settled IS NOT NULL)),
            CHECK (reported_micros IS NULL OR (settled IS NOT NULL AND settled = 1))
        );",
    )
}

/// Abort the transaction unless the new cap exceeds the recorded one in the
/// same currency (B-6). It selects a row only then, and that row's null batch
/// id cannot be inserted, so whatever else the caller staged rolls back too.
const REFUSE_UNLESS_RAISED_SQL: &str = "INSERT INTO embedding_spend
        (scope_id, model_revision, batch_id, created, updated)
    SELECT scope_id, model_revision, NULL, 0, 0 FROM embedding_spend
    WHERE scope_id = ?1 AND model_revision = ?2 AND batch_id = ''
      AND (authorized_micros >= ?3 OR currency <> ?4)";

/// Record the first authorization, or raise it and clear the pause in the
/// same statement (B-6). The debits are untouched.
const AUTHORIZE_SQL: &str = "INSERT INTO embedding_spend
        (scope_id, model_revision, batch_id, authorized_micros, currency, paused,
         created, updated)
    VALUES (?1, ?2, '', ?3, ?4, 0, ?5, ?5)
    ON CONFLICT (scope_id, model_revision, batch_id) DO UPDATE SET
        authorized_micros = excluded.authorized_micros, paused = 0,
        updated = excluded.updated";

/// The atomic compare-and-debit of B-5: a row is inserted only while an
/// unpaused authorization in the same currency has spent less than its cap
/// and the ceiling fits in what is left. It subtracts from the cap, so no
/// ceiling can overflow the comparison.
const ADMIT_SQL: &str = "INSERT INTO embedding_spend
        (scope_id, model_revision, batch_id, ceiling_micros, settled, created, updated)
    SELECT ?1, ?2, ?3, ?4, 0, ?5, ?5 FROM embedding_spend AS cap
    WHERE cap.scope_id = ?1 AND cap.model_revision = ?2 AND cap.batch_id = ''
      AND cap.paused = 0 AND cap.currency = ?6
      AND cap.authorized_micros > (
        SELECT COALESCE(SUM(COALESCE(reported_micros, ceiling_micros)), 0)
        FROM embedding_spend
        WHERE scope_id = ?1 AND model_revision = ?2 AND batch_id <> '')
      AND cap.authorized_micros - (
        SELECT COALESCE(SUM(COALESCE(reported_micros, ceiling_micros)), 0)
        FROM embedding_spend
        WHERE scope_id = ?1 AND model_revision = ?2 AND batch_id <> '') >= ?4";

/// Pause the pass when the statement before it admitted nothing (B-5). It
/// runs in the same transaction, so a raise cannot fall between the refusal
/// and the pause and be undone by it.
const PAUSE_REFUSED_SQL: &str = "UPDATE embedding_spend SET paused = 1, updated = ?4
    WHERE scope_id = ?1 AND model_revision = ?2 AND batch_id = '' AND currency = ?5
      AND NOT EXISTS (
        SELECT 1 FROM embedding_spend AS debit
        WHERE debit.scope_id = ?1 AND debit.model_revision = ?2 AND debit.batch_id = ?3)";

/// Settle one debit once. A null report keeps the ceiling.
const SETTLE_SQL: &str = "UPDATE embedding_spend
    SET settled = 1, reported_micros = ?4, updated = ?5
    WHERE scope_id = ?1 AND model_revision = ?2 AND batch_id = ?3 AND batch_id <> ''
      AND settled = 0";

/// Pause the pass once what has been settled reaches the cap (B-5).
const PAUSE_SPENT_SQL: &str = "UPDATE embedding_spend SET paused = 1, updated = ?3
    WHERE scope_id = ?1 AND model_revision = ?2 AND batch_id = ''
      AND authorized_micros <= (
        SELECT COALESCE(SUM(COALESCE(reported_micros, ceiling_micros)), 0)
        FROM embedding_spend
        WHERE scope_id = ?1 AND model_revision = ?2 AND settled = 1)";

/// Every authorization of one scope with the sums over its debits, read in
/// one statement.
const STATUS_SQL: &str = "SELECT cap.model_revision AS revision, cap.currency AS currency,
        cap.authorized_micros AS authorized, cap.paused AS paused,
        (SELECT COALESCE(SUM(COALESCE(reported_micros, ceiling_micros)), 0)
         FROM embedding_spend
         WHERE scope_id = ?1 AND model_revision = cap.model_revision
           AND batch_id <> '') AS spent,
        (SELECT COALESCE(SUM(MAX(reported_micros - ceiling_micros, 0)), 0)
         FROM embedding_spend
         WHERE scope_id = ?1 AND model_revision = cap.model_revision
           AND batch_id <> '') AS overrun
    FROM embedding_spend AS cap
    WHERE cap.scope_id = ?1 AND cap.batch_id = ''
    ORDER BY cap.model_revision";

/// The decision kind of an authorization and of a raise.
const KIND_AUTHORIZE: &str = "embedding.authorize_spend";

const TOTALS_SQL: &str = "SELECT currency, COUNT(*) AS passes, SUM(paused) AS paused,
        SUM(authorized) AS authorized_micros, SUM(spent) AS spent_micros,
        SUM(MAX(authorized - spent, 0)) AS remaining_micros
    FROM (SELECT cap.currency AS currency, cap.paused AS paused,
            cap.authorized_micros AS authorized,
            (SELECT COALESCE(SUM(COALESCE(reported_micros, ceiling_micros)), 0)
             FROM embedding_spend AS debit
             WHERE debit.scope_id = cap.scope_id AND debit.model_revision = cap.model_revision
               AND debit.batch_id <> '') AS spent
          FROM embedding_spend AS cap WHERE cap.batch_id = '')
    GROUP BY currency ORDER BY currency";

const DEBIT_SQL: &str = "SELECT batch_id, ceiling_micros, reported_micros FROM embedding_spend
    WHERE scope_id = ?1 AND model_revision = ?2 AND batch_id = ?3 AND batch_id <> ''";

const OVERRUNS_SQL: &str = "SELECT batch_id, ceiling_micros, reported_micros FROM embedding_spend
    WHERE scope_id = ?1 AND model_revision = ?2 AND batch_id <> ''
      AND reported_micros > ceiling_micros
    ORDER BY batch_id LIMIT ?3";

/// A total an operator approved for one scope and target revision (B-4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpendGrant {
    /// The scope, by its stored id.
    pub scope_id: String,
    /// The target model revision.
    pub revision: u32,
    /// The total cap, not an increment.
    pub cap_micros: u64,
    /// Three uppercase letters.
    pub currency: String,
}

/// What an operator approved, and what they saw when they did (B-4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Approval {
    /// The operator, by their subject.
    pub by: Sub,
    /// The target model.
    pub model_id: String,
    /// The target model revision.
    pub revision: u32,
    /// The total cap, not an increment.
    pub cap_micros: u64,
    /// Three uppercase letters.
    pub currency: String,
    /// The preview: live memories of the scope.
    pub memories: u64,
    /// The preview: chunks the pass would send.
    pub chunks_to_embed: u64,
    /// The preview: estimated input tokens.
    pub input_tokens: Option<u64>,
    /// The preview: the estimated cost.
    pub estimated_micros: u64,
}

/// The passes of the whole deployment in one currency (B-7). It names no scope.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct SpendTotals {
    /// The currency of the amounts.
    pub currency: String,
    /// Passes with an authorization.
    pub passes: u64,
    /// Of these, how many are paused at their cap.
    pub paused: u64,
    /// The sum of the caps.
    pub authorized_micros: u64,
    /// The sum of what was spent.
    pub spent_micros: u64,
    /// The sum of what each pass has left.
    pub remaining_micros: u64,
}

/// The ceiling of one batch, to be debited before it is dispatched (B-5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BatchDebit {
    /// The scope, by its stored id.
    pub scope_id: String,
    /// The target model revision.
    pub revision: u32,
    /// Names this dispatch. A retry is another dispatch with another id.
    pub batch_id: String,
    /// The batch at the provider's maximum price.
    pub ceiling_micros: u64,
    /// The currency the ceiling was priced in.
    pub currency: String,
}

/// An authorization and what has been spent against it (B-7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpendStatus {
    /// The target model revision.
    pub revision: u32,
    /// The currency of every amount here.
    pub currency: String,
    /// The authorized total.
    pub authorized_micros: u64,
    /// Settled debits at what was reported, unsettled ones at their ceiling.
    pub spent_micros: u64,
    /// What is left, and zero when the spend is past the cap.
    pub remaining_micros: u64,
    /// By how much reports exceeded their ceilings, in total.
    pub overrun_micros: u64,
    /// Whether the pass is paused at its cap.
    pub paused: bool,
}

/// A batch a provider billed above its ceiling (B-5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Overrun {
    /// The batch.
    pub batch_id: String,
    /// What admission debited.
    pub ceiling_micros: u64,
    /// What the provider reported.
    pub reported_micros: u64,
}

/// What [`EmbeddingSpendRepo::authorize`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Authorized {
    /// The cap is recorded, with everything staged beside it.
    Recorded(SpendStatus),
    /// Nothing was written: the cap does not exceed the recorded one, or is
    /// in another currency. The status is the recorded one (B-6).
    Refused(SpendStatus),
}

/// What [`EmbeddingSpendRepo::admit`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Admission {
    /// The debit is recorded and the batch may be dispatched.
    Admitted,
    /// Nothing was debited and the pass is paused until the cap is raised.
    CapReached(SpendStatus),
    /// No authorization covers this scope and revision.
    NotAuthorized,
    /// The ceiling is priced in another currency than the authorization.
    CurrencyMismatch(SpendStatus),
}

/// What [`EmbeddingSpendRepo::settle`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Settlement {
    /// The debit is settled. `overrun` is set when the report passed the
    /// ceiling.
    Settled {
        /// The authorization after settlement.
        status: SpendStatus,
        /// The anomaly of B-5.
        overrun: Option<Overrun>,
    },
    /// The debit was settled before; nothing changed.
    AlreadySettled,
    /// No such debit, as after the scope was erased.
    Unknown,
}

#[derive(Debug, Deserialize)]
struct StatusRow {
    revision: i64,
    currency: String,
    authorized: i64,
    paused: i64,
    spent: i64,
    overrun: i64,
}

#[derive(Debug, Deserialize)]
struct DebitRow {
    batch_id: String,
    ceiling_micros: i64,
    reported_micros: Option<i64>,
}

/// The spend record of remote re-embedding passes.
#[derive(Clone, Copy, Debug, Default)]
pub struct EmbeddingSpendRepo;

impl EmbeddingSpendRepo {
    /// The repository.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Record a first authorization, or raise one to a larger total (B-4,
    /// B-6). A raise clears the pause and keeps every debit.
    ///
    /// `with` commits in the same transaction and only if the cap does: it is
    /// where the caller stages the Decision, so that a refused cap appears
    /// nowhere in the ledger (FR-006).
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] for an empty scope, a zero revision, a cap that
    /// is zero or above [`MAX_SPEND_MICROS`], or a malformed currency; store
    /// errors, including those of the statements in `with`.
    pub async fn authorize(
        &self,
        store: &StoreHandle,
        grant: &SpendGrant,
        with: TxnBuilder,
        now: UnixSeconds,
    ) -> Result<Authorized, Error> {
        check_pass(&grant.scope_id, grant.revision)?;
        check_currency(&grant.currency)?;
        if grant.cap_micros == 0 {
            return Err(Error::Validation("a cost cap must be positive".to_owned()));
        }
        let cap = micros_to_sql(grant.cap_micros)?;
        let at = Value::Integer(seconds_to_sql(now));
        let pass = || {
            vec![
                Value::from(grant.scope_id.as_str()),
                Value::Integer(i64::from(grant.revision)),
                Value::Integer(cap),
                Value::from(grant.currency.as_str()),
            ]
        };
        let mut statements = vec![
            Statement::with_params(REFUSE_UNLESS_RAISED_SQL, pass()),
            Statement::with_params(AUTHORIZE_SQL, {
                let mut values = pass();
                values.push(at);
                values
            }),
        ];
        statements.extend(with.into_statements());
        let committed = store.txn(statements).await;
        let status = self.status(store, &grant.scope_id, grant.revision).await?;
        match (committed, status) {
            (Ok(_), Some(status)) => Ok(Authorized::Recorded(status)),
            (Ok(_), None) => Err(Error::Integrity(
                "an authorization committed and cannot be read back".to_owned(),
            )),
            (Err(Error::Conflict(_)), Some(status))
                if status.authorized_micros >= grant.cap_micros
                    || status.currency != grant.currency =>
            {
                Ok(Authorized::Refused(status))
            }
            (Err(error), _) => Err(error),
        }
    }

    /// [`Self::authorize`] on an operator's approval: the cap and the Decision
    /// that names the operator, the scope, the target, the cap and the preview
    /// commit together (B-4, B-6). A refused cap leaves no Decision (FR-006).
    ///
    /// # Errors
    ///
    /// Those of [`Self::authorize`].
    pub async fn approve(
        &self,
        store: &StoreHandle,
        scope: &Scope,
        approval: &Approval,
        now: UnixSeconds,
    ) -> Result<Authorized, Error> {
        let grant = SpendGrant {
            scope_id: ScopeId::of(scope).as_str().to_owned(),
            revision: approval.revision,
            cap_micros: approval.cap_micros,
            currency: approval.currency.clone(),
        };
        let decision = Decision::new(
            DecisionId::new(format!(
                "{KIND_AUTHORIZE}-{}",
                uuid::Uuid::now_v7().simple()
            )),
            DecisionKind::new(KIND_AUTHORIZE),
            approval.by.clone(),
            Outcome::Allow,
            "an operator authorized what a re-embedding pass may cost in total",
        )
        .with_payload(serde_json::json!({
            "scope": scope.to_string(),
            "reason_code": ReasonCode::EmbeddingSpend.label(),
            "model_id": approval.model_id,
            "model_revision": approval.revision,
            "cap_micros": approval.cap_micros,
            "currency": approval.currency,
            "preview": {
                "memories": approval.memories,
                "chunks_to_embed": approval.chunks_to_embed,
                "estimated_input_tokens": approval.input_tokens,
                "estimated_cost_micros": approval.estimated_micros,
            },
        }));
        let mut with = TxnBuilder::new();
        with.push(DecisionOutbox::stage(scope, &decision, now)?);
        self.authorize(store, &grant, with, now).await
    }

    /// The totals of every pass of the deployment, by currency (B-7).
    ///
    /// # Errors
    ///
    /// Store errors.
    pub async fn totals(&self, store: &impl ReadStore) -> Result<Vec<SpendTotals>, Error> {
        store.query_consistent(TOTALS_SQL, vec![]).await
    }

    /// Debit a batch's ceiling against what remains, or pause the pass (B-5).
    ///
    /// Only [`Admission::Admitted`] permits a provider call.
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] for malformed input; [`Error::Conflict`] when
    /// the batch id was debited before, which admits nothing; store errors.
    pub async fn admit(
        &self,
        store: &StoreHandle,
        debit: &BatchDebit,
        now: UnixSeconds,
    ) -> Result<Admission, Error> {
        check_pass(&debit.scope_id, debit.revision)?;
        check_batch_id(&debit.batch_id)?;
        check_currency(&debit.currency)?;
        let ceiling = micros_to_sql(debit.ceiling_micros)?;
        let scope = Value::from(debit.scope_id.as_str());
        let revision = Value::Integer(i64::from(debit.revision));
        let batch = Value::from(debit.batch_id.as_str());
        let currency = Value::from(debit.currency.as_str());
        let at = Value::Integer(seconds_to_sql(now));
        let results = store
            .txn(vec![
                Statement::with_params(
                    ADMIT_SQL,
                    vec![
                        scope.clone(),
                        revision.clone(),
                        batch.clone(),
                        Value::Integer(ceiling),
                        at.clone(),
                        currency.clone(),
                    ],
                ),
                Statement::with_params(
                    PAUSE_REFUSED_SQL,
                    vec![scope, revision, batch, at, currency],
                ),
            ])
            .await?;
        if results
            .first()
            .is_some_and(|result| result.rows_affected == 1)
        {
            return Ok(Admission::Admitted);
        }
        if self
            .debit(store, &debit.scope_id, debit.revision, &debit.batch_id)
            .await?
            .is_some()
        {
            return Err(Error::Conflict(format!(
                "batch {} was debited before",
                debit.batch_id
            )));
        }
        Ok(
            match self.status(store, &debit.scope_id, debit.revision).await? {
                None => Admission::NotAuthorized,
                Some(status) if status.currency != debit.currency => {
                    Admission::CurrencyMismatch(status)
                }
                Some(status) => Admission::CapReached(status),
            },
        )
    }

    /// Replace a debit's ceiling with what the provider reported, or keep the
    /// ceiling when it reported nothing (B-5). A report above the ceiling is
    /// recorded as it is and returned as an [`Overrun`].
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] for malformed input or a report above
    /// [`MAX_SPEND_MICROS`], which leaves the debit at its ceiling; store
    /// errors.
    pub async fn settle(
        &self,
        store: &StoreHandle,
        scope_id: &str,
        revision: u32,
        batch_id: &str,
        reported_micros: Option<u64>,
        now: UnixSeconds,
    ) -> Result<Settlement, Error> {
        check_pass(scope_id, revision)?;
        check_batch_id(batch_id)?;
        let reported = reported_micros
            .map(micros_to_sql)
            .transpose()?
            .map_or(Value::Null, Value::Integer);
        let scope = Value::from(scope_id);
        let model = Value::Integer(i64::from(revision));
        let at = Value::Integer(seconds_to_sql(now));
        let results = store
            .txn(vec![
                Statement::with_params(
                    SETTLE_SQL,
                    vec![
                        scope.clone(),
                        model.clone(),
                        Value::from(batch_id),
                        reported,
                        at.clone(),
                    ],
                ),
                Statement::with_params(PAUSE_SPENT_SQL, vec![scope, model, at]),
            ])
            .await?;
        let changed = results
            .first()
            .is_some_and(|result| result.rows_affected == 1);
        let Some(debit) = self.debit(store, scope_id, revision, batch_id).await? else {
            return Ok(Settlement::Unknown);
        };
        if !changed {
            return Ok(Settlement::AlreadySettled);
        }
        let Some(status) = self.status(store, scope_id, revision).await? else {
            return Ok(Settlement::Unknown);
        };
        let overrun = match debit.reported_micros {
            Some(reported) if reported > debit.ceiling_micros => Some(overrun(debit)?),
            _ => None,
        };
        Ok(Settlement::Settled { status, overrun })
    }

    /// Every authorization of one scope, by revision (B-7).
    ///
    /// # Errors
    ///
    /// Store errors or a corrupt stored value.
    pub async fn statuses(
        &self,
        store: &impl ReadStore,
        scope_id: &str,
    ) -> Result<Vec<SpendStatus>, Error> {
        let rows: Vec<StatusRow> = store
            .query_consistent(STATUS_SQL, vec![Value::from(scope_id)])
            .await?;
        rows.into_iter().map(SpendStatus::try_from).collect()
    }

    /// The authorization of one scope and revision, if there is one.
    ///
    /// # Errors
    ///
    /// Store errors or a corrupt stored value.
    pub async fn status(
        &self,
        store: &impl ReadStore,
        scope_id: &str,
        revision: u32,
    ) -> Result<Option<SpendStatus>, Error> {
        Ok(self
            .statuses(store, scope_id)
            .await?
            .into_iter()
            .find(|status| status.revision == revision))
    }

    /// The batches billed above their ceilings, at most `limit` and never
    /// more than [`MAX_OVERRUN_ROWS`].
    ///
    /// # Errors
    ///
    /// Store errors or a corrupt stored value.
    pub async fn overruns(
        &self,
        store: &impl ReadStore,
        scope_id: &str,
        revision: u32,
        limit: u32,
    ) -> Result<Vec<Overrun>, Error> {
        let rows: Vec<DebitRow> = store
            .query_consistent(
                OVERRUNS_SQL,
                vec![
                    Value::from(scope_id),
                    Value::Integer(i64::from(revision)),
                    Value::Integer(i64::from(limit.min(MAX_OVERRUN_ROWS))),
                ],
            )
            .await?;
        rows.into_iter().map(overrun).collect()
    }

    async fn debit(
        &self,
        store: &StoreHandle,
        scope_id: &str,
        revision: u32,
        batch_id: &str,
    ) -> Result<Option<DebitRow>, Error> {
        let rows: Vec<DebitRow> = store
            .query_consistent(
                DEBIT_SQL,
                vec![
                    Value::from(scope_id),
                    Value::Integer(i64::from(revision)),
                    Value::from(batch_id),
                ],
            )
            .await?;
        Ok(rows.into_iter().next())
    }
}

/// Remove a scope's authorizations and debits (scope erasure, 014 B-8;
/// 049 D-11). With the authorization gone, nothing more can be admitted.
pub fn stage_scope_erasure(txn: &mut TxnBuilder, scope_id: &str) {
    txn.push(Statement::with_params(
        "DELETE FROM embedding_spend WHERE scope_id = ?1",
        vec![Value::from(scope_id)],
    ));
}

impl TryFrom<StatusRow> for SpendStatus {
    type Error = Error;

    fn try_from(row: StatusRow) -> Result<Self, Error> {
        let authorized = micros_from_sql(row.authorized)?;
        let spent = micros_from_sql(row.spent)?;
        Ok(Self {
            revision: u32::try_from(row.revision)
                .map_err(|_| Error::Integrity("spend revision is outside u32".to_owned()))?,
            currency: row.currency,
            authorized_micros: authorized,
            spent_micros: spent,
            remaining_micros: authorized.saturating_sub(spent),
            overrun_micros: micros_from_sql(row.overrun)?,
            paused: row.paused != 0,
        })
    }
}

fn overrun(row: DebitRow) -> Result<Overrun, Error> {
    Ok(Overrun {
        ceiling_micros: micros_from_sql(row.ceiling_micros)?,
        reported_micros: micros_from_sql(row.reported_micros.unwrap_or(0))?,
        batch_id: row.batch_id,
    })
}

fn check_pass(scope_id: &str, revision: u32) -> Result<(), Error> {
    if scope_id.is_empty() || revision == 0 {
        return Err(Error::Validation(
            "spend is recorded for a scope and a model revision".to_owned(),
        ));
    }
    Ok(())
}

fn check_currency(currency: &str) -> Result<(), Error> {
    if currency.len() != 3 || !currency.bytes().all(|byte| byte.is_ascii_uppercase()) {
        return Err(Error::Validation(
            "a currency is a three-letter uppercase code".to_owned(),
        ));
    }
    Ok(())
}

/// An id shape that cannot carry a sentence. The message never quotes it.
fn check_batch_id(batch_id: &str) -> Result<(), Error> {
    let shaped = batch_id
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"._:/-".contains(&byte));
    if batch_id.is_empty() || batch_id.len() > MAX_BATCH_ID_BYTES || !shaped {
        return Err(Error::Validation(format!(
            "a batch id holds 1 to {MAX_BATCH_ID_BYTES} letters, digits or ._:/-"
        )));
    }
    Ok(())
}

fn micros_to_sql(micros: u64) -> Result<i64, Error> {
    i64::try_from(micros)
        .ok()
        .filter(|_| micros <= MAX_SPEND_MICROS)
        .ok_or_else(|| {
            Error::Validation(format!(
                "an amount is at most {MAX_SPEND_MICROS} micro-units"
            ))
        })
}

fn micros_from_sql(micros: i64) -> Result<u64, Error> {
    u64::try_from(micros).map_err(|_| Error::Integrity("a stored amount is negative".to_owned()))
}
