//! Durable one-use admission and mismatch accounting (068 B-3, B-4, B-8).

use aicortex_types::{MemoryId, Scope};
use rahi_ledger::{Decision, Ledger};
use rahi_store::{Migration, Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, Sub, UnixSeconds};
use serde::Deserialize;

use crate::ScopeId;
use crate::scope_repo::seconds_to_sql;

/// The next schema version (068 B-4).
pub const VERSION: u32 = crate::migrations::DECISION_OUTBOX_VERSION + 1;

/// Erasure-aware migration (068 B-4, B-6). Older binaries cannot erase this table.
#[must_use]
pub fn migration() -> Migration {
    Migration::new(
        VERSION,
        "aicortex gate overrides",
        "
        CREATE TABLE gate_override (
            refusal_decision TEXT NOT NULL UNIQUE,
            scope_id TEXT NOT NULL,
            key_id TEXT NOT NULL REFERENCES decision_key(key_id) ON DELETE CASCADE,
            memory_id TEXT,
            operator_sub TEXT NOT NULL,
            reason_code TEXT NOT NULL,
            justification TEXT NOT NULL DEFAULT '',
            mismatch_count INTEGER NOT NULL DEFAULT 0 CHECK (mismatch_count BETWEEN 0 AND 3),
            locked INTEGER NOT NULL DEFAULT 0 CHECK (locked IN (0, 1)),
            created INTEGER NOT NULL
        );
        -- 068 D-4: B-3 reads a refusal from the outbox by id. The index is
        -- the outbox's, so it carries the outbox's name.
        CREATE INDEX decision_outbox_decision_id ON decision_outbox (decision_id);
        CREATE INDEX gate_override_memory ON gate_override (scope_id, memory_id);
    ",
    )
}

/// The state needed before comparing a digest (068 B-8).
#[derive(Deserialize)]
pub struct OverrideState {
    /// A successful admission already consumed this refusal.
    pub memory_id: Option<String>,
    /// Three mismatches permanently close comparison while the key exists.
    pub locked: i64,
}

/// Reads and transaction staging for operator overrides (068 B-3 to B-9).
pub struct GateOverrideRepo;

impl GateOverrideRepo {
    /// Read an indexed outbox payload first, then the resident ledger (068 B-3).
    /// Both reads are bound to `owner` (068 D-4): a refusal recorded in a
    /// scope another subject owns is never read. The fallback is linear
    /// because the ledger exposes no public id lookup.
    ///
    /// # Errors
    /// Store, ledger or payload decoding failures.
    pub async fn refusal(
        store: &StoreHandle,
        ledger: &Ledger,
        owner: &Sub,
        id: &str,
    ) -> Result<Option<Decision>, Error> {
        let prefix = format!("{}/", owner.as_str());
        #[derive(Deserialize)]
        struct Row {
            decision: String,
        }
        let rows: Vec<Row> = store
            .query_consistent(
                "SELECT decision FROM decision_outbox WHERE decision_id = ?1 \
                 AND substr(json_extract(decision, '$.payload.scope'), 1, length(?2)) = ?2",
                vec![Value::from(id), Value::from(prefix.as_str())],
            )
            .await?;
        if let Some(row) = rows.into_iter().next() {
            return serde_json::from_str(&row.decision)
                .map(Some)
                .map_err(|_| Error::Integrity("invalid refusal Decision".into()));
        }
        for record in ledger.records().await? {
            let decision = record.decision()?;
            let owned = decision
                .payload
                .as_value()
                .get("scope")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|scope| scope.starts_with(&prefix));
            if decision.id.as_str() == id && owned {
                return Ok(Some(decision));
            }
        }
        Ok(None)
    }

    /// Read lock and consumption state through the leader (068 B-4, B-8).
    ///
    /// # Errors
    /// Store errors.
    pub async fn state(
        store: &StoreHandle,
        scope: &Scope,
        refusal: &str,
    ) -> Result<Option<OverrideState>, Error> {
        let rows: Vec<OverrideState> = store.query_consistent(
            "SELECT memory_id, locked FROM gate_override WHERE scope_id = ?1 AND refusal_decision = ?2",
            vec![Value::from(&ScopeId::of(scope)), Value::from(refusal)],
        ).await?;
        Ok(rows.into_iter().next())
    }

    /// Count a mismatch atomically with its refusing Decision (068 B-8, B-9).
    /// An erased key cannot recreate a record; a consumed refusal is immutable.
    pub fn mismatch(
        txn: &mut TxnBuilder,
        scope: &Scope,
        refusal: &str,
        key: &str,
        by: &Sub,
        now: UnixSeconds,
    ) {
        txn.push(Statement::with_params(
            "INSERT INTO gate_override
             (refusal_decision, scope_id, key_id, operator_sub, reason_code, mismatch_count, locked, created)
             SELECT ?1, ?2, ?3, ?4, 'policy_denied', 1, 0, ?5
             WHERE EXISTS (SELECT 1 FROM decision_key WHERE scope_id = ?2 AND key_id = ?3)
             ON CONFLICT (refusal_decision) DO UPDATE SET
                 mismatch_count = min(3, gate_override.mismatch_count + 1),
                 locked = (gate_override.mismatch_count >= 2)
             WHERE gate_override.scope_id = ?2 AND gate_override.memory_id IS NULL",
            vec![Value::from(refusal), Value::from(&ScopeId::of(scope)), Value::from(key),
                 Value::from(by.as_str()), Value::Integer(seconds_to_sql(now))],
        ));
    }

    /// Consume a refusal in the admission transaction (068 B-4, B-6).
    /// A missing key, a locked refusal, or a concurrent winner aborts the whole batch.
    pub fn admit(txn: &mut TxnBuilder, admission: &OverrideAdmission<'_>) {
        let a = admission;
        txn.push(Statement::with_params(
            "INSERT INTO gate_override
             (refusal_decision, scope_id, key_id, memory_id, operator_sub, reason_code, justification, created)
             VALUES (?1, CASE WHEN EXISTS (SELECT 1 FROM decision_key WHERE scope_id = ?2 AND key_id = ?3
                 AND memory_id IS NULL) THEN ?2 ELSE NULL END, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT (refusal_decision) DO UPDATE SET
                 scope_id = CASE WHEN gate_override.scope_id = excluded.scope_id
                     AND gate_override.locked = 0 AND gate_override.memory_id IS NULL
                     THEN excluded.scope_id ELSE NULL END,
                 memory_id = excluded.memory_id, operator_sub = excluded.operator_sub,
                 reason_code = excluded.reason_code, justification = excluded.justification",
            vec![Value::from(a.refusal), Value::from(&ScopeId::of(a.scope)), Value::from(a.key),
                Value::from(a.memory.to_string()), Value::from(a.by.as_str()), Value::from(a.reason),
                Value::from(a.justification), Value::Integer(seconds_to_sql(a.now))],
        ));
        // Memory erasure destroys the binding key too, so deletion of the
        // erasable override record cannot make this refusal reusable (068 B-4).
        txn.push(Statement::with_params(
            "UPDATE decision_key SET memory_id = ?3 WHERE scope_id = ?1 AND key_id = ?2",
            vec![
                Value::from(&ScopeId::of(a.scope)),
                Value::from(a.key),
                Value::from(a.memory.to_string()),
            ],
        ));
    }
}

/// Admission values staged together (068 B-4, B-6).
pub struct OverrideAdmission<'a> {
    /// Original refusal identifier.
    pub refusal: &'a str,
    /// Admitted scope.
    pub scope: &'a Scope,
    /// Refusal digest key.
    pub key: &'a str,
    /// New memory identifier.
    pub memory: MemoryId,
    /// Interactive operator subject.
    pub by: &'a Sub,
    /// Verified gate reason code.
    pub reason: &'a str,
    /// Erasable operator prose, never included in a Decision.
    pub justification: &'a str,
    /// Creation timestamp.
    pub now: UnixSeconds,
}
