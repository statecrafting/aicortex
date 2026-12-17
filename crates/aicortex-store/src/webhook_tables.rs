//! Scope-owned bindings, one-use link codes and clip keys (032 B-2, D-2, D-4).

use aicortex_types::Scope;
use rahi_store::{Migration, Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, UnixSeconds};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};

use crate::{ScopeId, ScopeRepo};

/// Erasure-aware schema version (032 D-2).
pub const VERSION: u32 = crate::gate_override_table::VERSION + 1;

/// Older binaries cannot erase these secrets (032 D-2).
#[must_use]
pub fn migration() -> Migration {
    Migration::new(
        VERSION,
        "aicortex webhook bindings",
        "
        CREATE TABLE webhook_binding (
            id TEXT PRIMARY KEY, scope_id TEXT NOT NULL REFERENCES scope(scope_id),
            scope TEXT NOT NULL, platform TEXT NOT NULL, workspace TEXT NOT NULL,
            external_user TEXT NOT NULL, UNIQUE(platform, workspace, external_user)
        );
        CREATE INDEX webhook_binding_scope ON webhook_binding(scope_id);
        CREATE TABLE webhook_link (
            id TEXT PRIMARY KEY, scope_id TEXT NOT NULL REFERENCES scope(scope_id),
            platform TEXT NOT NULL, digest BLOB NOT NULL, expires INTEGER NOT NULL,
            used INTEGER NOT NULL DEFAULT 0 CHECK(used IN (0, 1))
        );
        CREATE INDEX webhook_link_scope ON webhook_link(scope_id);
        CREATE TABLE webhook_key (
            binding_id TEXT PRIMARY KEY REFERENCES webhook_binding(id) ON DELETE CASCADE,
            scope_id TEXT NOT NULL REFERENCES scope(scope_id), secret BLOB NOT NULL
        );
        CREATE TABLE webhook_attempt (
            scope_id TEXT NOT NULL REFERENCES scope(scope_id), workspace TEXT NOT NULL,
            external_user TEXT NOT NULL, attempts INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY(scope_id, workspace, external_user)
        );
    ",
    )
}

/// A binding's public metadata. Keys never serialize (032 D-2).
#[derive(Clone, Deserialize, Serialize)]
pub struct Binding {
    /// Opaque binding identifier.
    pub id: String,
    /// Resolved scope, never accepted from a webhook body.
    pub scope: Scope,
    /// Verified platform.
    pub platform: String,
    /// External workspace identifier.
    pub workspace: String,
    /// External user identifier.
    pub external_user: String,
}

#[derive(Deserialize)]
struct BindingRow {
    id: String,
    scope: String,
    platform: String,
    workspace: String,
    external_user: String,
}

impl TryFrom<BindingRow> for Binding {
    type Error = Error;
    fn try_from(row: BindingRow) -> Result<Self, Error> {
        Ok(Self {
            id: row.id,
            scope: serde_json::from_str(&row.scope)
                .map_err(|_| Error::Integrity("invalid webhook scope".into()))?,
            platform: row.platform,
            workspace: row.workspace,
            external_user: row.external_user,
        })
    }
}

/// An unbound identity's attempts visible within a bound workspace (032 B-2).
#[derive(Deserialize, Serialize)]
pub struct Attempt {
    /// External workspace.
    pub workspace: String,
    /// External user.
    pub external_user: String,
    /// Number of attempts.
    pub attempts: i64,
}

/// Repository operations, always scoped after identity resolution (032 B-2).
pub struct WebhookRepo;

impl WebhookRepo {
    /// Resolve a signed platform identity, the unauthenticated lookup (032 B-2).
    /// # Errors
    /// Store or persisted scope errors.
    pub async fn identity(
        store: &StoreHandle,
        team: &str,
        user: &str,
    ) -> Result<Option<Binding>, Error> {
        let rows: Vec<BindingRow> = store.query_consistent(
            "SELECT id, scope_id, scope, platform, workspace, external_user FROM webhook_binding
             WHERE platform = 'slack' AND workspace = ?1 AND external_user = ?2",
            vec![Value::from(team), Value::from(user)]).await?;
        rows.into_iter().next().map(Binding::try_from).transpose()
    }

    /// Resolve a browser binding without reading its key (032 D-2).
    /// # Errors
    /// Store or persisted scope errors.
    pub async fn browser(store: &StoreHandle, id: &str) -> Result<Option<Binding>, Error> {
        let rows: Vec<BindingRow> = store.query_consistent(
            "SELECT id, scope_id, scope, platform, workspace, external_user FROM webhook_binding
             WHERE id = ?1 AND platform = 'browser'", vec![Value::from(id)]).await?;
        rows.into_iter().next().map(Binding::try_from).transpose()
    }

    /// Read only the resolved scope's key (032 D-2).
    /// # Errors
    /// Store errors.
    pub async fn key(store: &StoreHandle, binding: &Binding) -> Result<Option<Vec<u8>>, Error> {
        #[derive(Deserialize)]
        struct Row {
            secret: Vec<u8>,
        }
        let rows: Vec<Row> = store
            .query_consistent(
                "SELECT secret FROM webhook_key WHERE scope_id = ?1 AND binding_id = ?2",
                vec![
                    Value::from(&ScopeId::of(&binding.scope)),
                    Value::from(binding.id.as_str()),
                ],
            )
            .await?;
        Ok(rows.into_iter().next().map(|row| row.secret))
    }

    /// List the caller's bindings (032 B-2).
    /// # Errors
    /// Store or persisted scope errors.
    pub async fn list(store: &StoreHandle, scope: &Scope) -> Result<Vec<Binding>, Error> {
        let rows: Vec<BindingRow> = store.query_consistent(
            "SELECT id, scope, platform, workspace, external_user FROM webhook_binding WHERE scope_id = ?1",
            vec![Value::from(&ScopeId::of(scope))]).await?;
        rows.into_iter().map(Binding::try_from).collect()
    }

    /// Count an unbound attempt for each scope currently bound to this workspace (032 B-2).
    /// # Errors
    /// Store or persisted scope errors.
    pub async fn unbound(store: &StoreHandle, team: &str, user: &str) -> Result<bool, Error> {
        // Workspace identity resolution is unauthenticated; every subsequent write binds its scope.
        let rows: Vec<BindingRow> = store.query_consistent(
            "SELECT id, scope_id, scope, platform, workspace, external_user FROM webhook_binding
             WHERE platform = 'slack' AND workspace = ?1", vec![Value::from(team)]).await?;
        let mut scopes = std::collections::BTreeSet::new();
        let mut txn = TxnBuilder::new();
        for row in rows {
            let binding = Binding::try_from(row)?;
            let scope = ScopeId::of(&binding.scope);
            if scopes.insert(scope.clone()) {
                txn.push(Statement::with_params(
                    "INSERT INTO webhook_attempt(scope_id, workspace, external_user, attempts)
                     SELECT ?1, ?2, ?3, 1 WHERE EXISTS
                         (SELECT 1 FROM webhook_binding WHERE scope_id = ?1 AND workspace = ?2)
                     ON CONFLICT(scope_id, workspace, external_user) DO UPDATE SET attempts = attempts + 1",
                    vec![Value::from(&scope), Value::from(team), Value::from(user)]));
            }
        }
        let recorded = !txn.is_empty();
        if recorded {
            store.txn(txn.into_statements()).await?;
        }
        Ok(recorded)
    }

    /// Attach attempts observed before the first binding to its resolved scope (032 B-2).
    /// # Errors
    /// Store errors.
    pub async fn attach_attempts(
        store: &StoreHandle,
        binding: &Binding,
        attempts: &[(String, u32)],
    ) -> Result<(), Error> {
        let mut txn = TxnBuilder::new();
        Self::guard(&mut txn, binding);
        for (user, count) in attempts {
            txn.push(Statement::with_params(
                "INSERT INTO webhook_attempt(scope_id, workspace, external_user, attempts) VALUES(?1, ?2, ?3, ?4)
                 ON CONFLICT(scope_id, workspace, external_user) DO UPDATE SET attempts = attempts + excluded.attempts",
                vec![Value::from(&ScopeId::of(&binding.scope)), Value::from(binding.workspace.as_str()),
                    Value::from(user.as_str()), Value::Integer(i64::from(*count))]));
        }
        store.txn(txn.into_statements()).await?;
        Ok(())
    }

    /// Read attempts only for workspaces still bound to this scope (032 B-2).
    /// # Errors
    /// Store errors.
    pub async fn attempts(store: &StoreHandle, scope: &Scope) -> Result<Vec<Attempt>, Error> {
        store.query_consistent(
            "SELECT workspace, external_user, attempts FROM webhook_attempt WHERE scope_id = ?1
             AND workspace IN (SELECT workspace FROM webhook_binding WHERE scope_id = ?1 AND platform = 'slack')",
            vec![Value::from(&ScopeId::of(scope))]).await
    }

    /// Mint a ten-minute code, storing only its digest (032 D-4).
    /// # Errors
    /// Entropy, serialization or store errors.
    pub async fn link_code(
        store: &StoreHandle,
        scope: &Scope,
        now: UnixSeconds,
    ) -> Result<String, Error> {
        let id = uuid::Uuid::now_v7().simple().to_string();
        let secret = random()?;
        let encoded =
            serde_json::to_vec(scope).map_err(|_| Error::Integrity("invalid scope".into()))?;
        let code = format!("{}.{}.{}", hex(&encoded), id, hex(&secret));
        let digest = code_digest(&code);
        let mut txn = TxnBuilder::new();
        ScopeRepo::ensure(&mut txn, scope, now);
        txn.push(Statement::with_params(
            "DELETE FROM webhook_link WHERE scope_id = ?1 AND (used = 1 OR expires <= ?2)",
            vec![
                Value::from(&ScopeId::of(scope)),
                Value::Integer(seconds(now)),
            ],
        ));
        txn.push(Statement::with_params(
            "INSERT INTO webhook_link(id, scope_id, platform, digest, expires) VALUES(?1, ?2, 'slack', ?3, ?4)",
            vec![Value::from(id), Value::from(&ScopeId::of(scope)), Value::Blob(digest.as_ref().to_vec()),
                Value::Integer(seconds(now).saturating_add(600))]));
        store.txn(txn.into_statements()).await?;
        Ok(code)
    }

    /// Consume a code and bind the signed identity in one transaction (032 D-4).
    /// # Errors
    /// Invalid, expired or used codes, competing bindings, and store errors.
    pub async fn link(
        store: &StoreHandle,
        code: &str,
        team: &str,
        user: &str,
        now: UnixSeconds,
    ) -> Result<(), Error> {
        let mut fields = code.split('.');
        let scope: Scope = fields
            .next()
            .and_then(unhex)
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .ok_or_else(invalid_code)?;
        let id = fields.next().ok_or_else(invalid_code)?;
        #[derive(Deserialize)]
        struct Row {
            digest: Vec<u8>,
        }
        let rows: Vec<Row> = store.query_consistent(
            "SELECT digest FROM webhook_link WHERE scope_id = ?1 AND id = ?2 AND platform = 'slack' AND used = 0 AND expires > ?3",
            vec![Value::from(&ScopeId::of(&scope)), Value::from(id), Value::Integer(seconds(now))]).await?;
        let row = rows.into_iter().next().ok_or_else(invalid_code)?;
        if !same_digest(code_digest(code).as_ref(), &row.digest) {
            return Err(invalid_code());
        }
        let binding = Binding {
            id: uuid::Uuid::now_v7().to_string(),
            scope,
            platform: "slack".into(),
            workspace: team.into(),
            external_user: user.into(),
        };
        let mut txn = TxnBuilder::new();
        // Missing or concurrently consumed codes abort even if the earlier read succeeded.
        txn.push(Statement::with_params(
            "INSERT INTO webhook_binding(id, scope_id, scope, platform, workspace, external_user)
             VALUES(?1, CASE WHEN EXISTS(SELECT 1 FROM webhook_link WHERE scope_id = ?2 AND id = ?7
                 AND used = 0 AND expires > ?8) THEN ?2 ELSE NULL END, ?3, ?4, ?5, ?6)",
            binding_values(&binding)?
                .into_iter()
                .chain([Value::from(id), Value::Integer(seconds(now))])
                .collect(),
        ));
        txn.push(Statement::with_params(
            "UPDATE webhook_link SET used = 1 WHERE scope_id = ?1 AND id = ?2",
            vec![Value::from(&ScopeId::of(&binding.scope)), Value::from(id)],
        ));
        store.txn(txn.into_statements()).await?;
        Ok(())
    }

    /// Mint a browser-only key and return it once (032 D-2).
    /// # Errors
    /// Entropy, serialization or store errors.
    pub async fn browser_key(
        store: &StoreHandle,
        scope: &Scope,
        now: UnixSeconds,
    ) -> Result<(Binding, String), Error> {
        let id = uuid::Uuid::now_v7().to_string();
        let binding = Binding {
            id: id.clone(),
            scope: scope.clone(),
            platform: "browser".into(),
            workspace: String::new(),
            external_user: id,
        };
        let key = random()?;
        let mut txn = TxnBuilder::new();
        ScopeRepo::ensure(&mut txn, scope, now);
        txn.push(Statement::with_params(
            "INSERT INTO webhook_binding(id, scope_id, scope, platform, workspace, external_user) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
            binding_values(&binding)?));
        txn.push(Statement::with_params(
            "INSERT INTO webhook_key(binding_id, scope_id, secret) VALUES(?1, ?2, ?3)",
            vec![
                Value::from(binding.id.as_str()),
                Value::from(&ScopeId::of(scope)),
                Value::Blob(key.to_vec()),
            ],
        ));
        store.txn(txn.into_statements()).await?;
        Ok((binding, hex(&key)))
    }

    /// Revoke a binding and its key together (032 D-2).
    /// # Errors
    /// Store errors.
    pub async fn delete(store: &StoreHandle, scope: &Scope, id: &str) -> Result<(), Error> {
        store
            .txn(vec![
                Statement::with_params(
                    "DELETE FROM webhook_key WHERE scope_id = ?1 AND binding_id = ?2",
                    vec![Value::from(&ScopeId::of(scope)), Value::from(id)],
                ),
                Statement::with_params(
                    "DELETE FROM webhook_binding WHERE scope_id = ?1 AND id = ?2",
                    vec![Value::from(&ScopeId::of(scope)), Value::from(id)],
                ),
            ])
            .await?;
        Ok(())
    }

    /// Fail a capture transaction if its binding has been revoked (032 D-2).
    pub fn guard(txn: &mut TxnBuilder, binding: &Binding) {
        txn.push(Statement::with_params(
            "INSERT INTO webhook_attempt(scope_id, workspace, external_user, attempts)
             SELECT NULL, '', '', 0 WHERE NOT EXISTS(SELECT 1 FROM webhook_binding WHERE scope_id = ?1 AND id = ?2)",
            vec![Value::from(&ScopeId::of(&binding.scope)), Value::from(binding.id.as_str())]));
    }
}

/// Erase keys before bindings, including unused codes and attempt history (032 D-2).
pub fn stage_scope_erasure(txn: &mut TxnBuilder, scope: &str) {
    for table in [
        "webhook_key",
        "webhook_link",
        "webhook_attempt",
        "webhook_binding",
    ] {
        txn.push(Statement::with_params(
            format!("DELETE FROM {table} WHERE scope_id = ?1"),
            vec![Value::from(scope)],
        ));
    }
}

fn binding_values(binding: &Binding) -> Result<Vec<Value>, Error> {
    Ok(vec![
        Value::from(binding.id.as_str()),
        Value::from(&ScopeId::of(&binding.scope)),
        Value::from(
            serde_json::to_string(&binding.scope)
                .map_err(|_| Error::Integrity("invalid scope".into()))?,
        ),
        Value::from(binding.platform.as_str()),
        Value::from(binding.workspace.as_str()),
        Value::from(binding.external_user.as_str()),
    ])
}

/// A link code is stored only as its SHA-256 (032 D-4). The code carries
/// 32 random bytes, so a plain hash suffices and no key is involved: the
/// browser key of D-2 stays the only credential that originates here.
fn code_digest(code: &str) -> ring::digest::Digest {
    ring::digest::digest(&ring::digest::SHA256, code.as_bytes())
}

/// Compare two digests without an early exit on the first differing byte.
fn same_digest(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .fold(0_u8, |acc, (a, b)| acc | (a ^ b))
            == 0
}
fn invalid_code() -> Error {
    Error::Validation("invalid link code".into())
}
fn seconds(now: UnixSeconds) -> i64 {
    i64::try_from(now.get()).unwrap_or(i64::MAX)
}
fn random() -> Result<[u8; 32], Error> {
    let mut bytes = [0; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| Error::Integrity("webhook entropy unavailable".into()))?;
    Ok(bytes)
}

/// Hex encoding of opaque bytes (032 D-2).
#[must_use]
pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// Strict hex decoding without indexing (032 B-1).
#[must_use]
pub fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    text.as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            let mut bytes = pair.iter();
            let high = char::from(*bytes.next()?).to_digit(16)?;
            let low = char::from(*bytes.next()?).to_digit(16)?;
            u8::try_from(high * 16 + low).ok()
        })
        .collect()
}
