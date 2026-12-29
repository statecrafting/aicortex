//! Who takes part in the coordination of a scope (spec 045 B-3, D-11, D-26).
//!
//! The owner of the scope lets subjects in and takes that away again, and only as a
//! person: a program that could do it could make itself the resolver of its own
//! work. Each change moves the scope's head, so a step that was decided on the
//! grants of before does not commit, and records its Decision in the same
//! transaction.

use aicortex_gate::{SecretRules, normalize, secrets};
use aicortex_types::{CoordinationRole, Scope};
use rahi_ledger::{Decision, DecisionId, DecisionKind, Outcome};
use rahi_store::{Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, Sub, UnixSeconds};
use serde::Deserialize;

use crate::coordination_fold::{Presence, Refusal};
use crate::coordination_read::Read;
use crate::coordination_repo::{
    Denial, Head, MAX_ATTEMPTS, Sender, head, lease_key, project, stage_head,
};
use crate::scope_repo::seconds_to_sql;
use crate::{DecisionOutbox, ReasonCode, ScopeId, ScopeRepo};

/// The most grants of one scope.
pub const MAX_GRANTS: u32 = 256;
/// The most bytes of a subject, a client, a repository or a consumer.
const MAX_NAME_BYTES: usize = 512;

/// One part that a subject has in a scope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrantKey {
    /// Who.
    pub subject: Sub,
    /// The one client it is for, or any.
    pub client: Option<String>,
    /// The part.
    pub role: CoordinationRole,
    /// The repository that a recipient works for. The other parts name none.
    pub repository: Option<String>,
}

/// A part that a subject has now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldGrant {
    /// Which.
    pub key: GrantKey,
    /// Whether it may cancel requests of others.
    pub may_cancel: bool,
    /// Who let it in, or changed it last.
    pub granted_by: Sub,
    /// When.
    pub granted: UnixSeconds,
}

/// What came of a change to the grants.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GrantChange {
    /// It is done and recorded.
    Changed,
    /// It was like that already. Nothing was written.
    Unchanged,
    /// Nothing was written.
    Refused(Denial),
}

#[derive(Clone, Copy)]
enum Wanted {
    Held { may_cancel: bool },
    Gone,
}

/// The grants of a scope.
#[derive(Clone, Copy, Debug, Default)]
pub struct CoordinationGrants;

impl CoordinationGrants {
    /// Every grant of the scope, for its owner in person.
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] for a scope that is not a project, and the store's
    /// error.
    pub async fn list(
        store: &StoreHandle,
        scope: &Scope,
        by: &Sender,
    ) -> Result<Read<Vec<HeldGrant>>, Error> {
        project(scope)?;
        if let Err(denial) = allowed(scope, by) {
            return Ok(Read::Refused(denial));
        }
        let rows: Vec<Row> = store
            .query_consistent(
                "SELECT subject, client, role, repository, may_cancel, granted_by, granted
                 FROM coordination_grant WHERE scope_id = ?1
                 ORDER BY subject, client, role, repository",
                vec![Value::from(&ScopeId::of(scope))],
            )
            .await?;
        let grants = rows.into_iter().map(HeldGrant::from).collect();
        Ok(Read::Found(grants))
    }

    /// Let `key` in, or change whether it may cancel requests of others.
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] for a scope that is not a project, and the store's
    /// error. After an error it is not known whether the change was recorded: asking
    /// again tells.
    pub async fn grant(
        store: &StoreHandle,
        scope: &Scope,
        by: &Sender,
        key: &GrantKey,
        may_cancel: bool,
        now: UnixSeconds,
    ) -> Result<GrantChange, Error> {
        Self::change(store, scope, by, key, Wanted::Held { may_cancel }, now).await
    }

    /// Take `key` away. What its holder did stays, and it takes no further step.
    ///
    /// # Errors
    ///
    /// As [`CoordinationGrants::grant`].
    pub async fn revoke(
        store: &StoreHandle,
        scope: &Scope,
        by: &Sender,
        key: &GrantKey,
        now: UnixSeconds,
    ) -> Result<GrantChange, Error> {
        Self::change(store, scope, by, key, Wanted::Gone, now).await
    }

    async fn change(
        store: &StoreHandle,
        scope: &Scope,
        by: &Sender,
        key: &GrantKey,
        wanted: Wanted,
        now: UnixSeconds,
    ) -> Result<GrantChange, Error> {
        project(scope)?;
        if let Err(denial) = allowed(scope, by).and_then(|()| checked(key, wanted)) {
            return Ok(GrantChange::Refused(denial));
        }
        let lease = store.lease(&lease_key(scope)).await?;
        let done = Self::attempts(store, scope, by, key, wanted, now).await;
        lease.release().await;
        done
    }

    async fn attempts(
        store: &StoreHandle,
        scope: &Scope,
        by: &Sender,
        key: &GrantKey,
        wanted: Wanted,
        now: UnixSeconds,
    ) -> Result<GrantChange, Error> {
        let id = ScopeId::of(scope);
        for _ in 0..MAX_ATTEMPTS {
            let before = head(store, &id).await?;
            let held = held(store, &id, key).await?;
            let answer = match (held.this, wanted) {
                (Some(cancels), Wanted::Held { may_cancel }) if (cancels == 1) == may_cancel => {
                    Some(GrantChange::Unchanged)
                }
                (None, Wanted::Gone) => Some(GrantChange::Unchanged),
                (None, Wanted::Held { .. }) if held.all >= i64::from(MAX_GRANTS) => {
                    Some(GrantChange::Refused(Denial::Limit {
                        what: "grants",
                        most: u64::from(MAX_GRANTS),
                    }))
                }
                _ => None,
            };
            if let Some(answer) = answer {
                if head(store, &id).await? == before {
                    return Ok(answer);
                }
                continue;
            }
            let txn = staged(scope, &id, before.as_ref(), by, key, wanted, now)?;
            let Err(error) = store.txn(txn.into_statements()).await else {
                return Ok(GrantChange::Changed);
            };
            if head(store, &id).await? == before {
                return Err(error);
            }
        }
        Ok(GrantChange::Refused(Denial::Busy))
    }
}

/// Only the owner of the scope, and only as a person (D-26, D-30).
pub(crate) fn allowed(scope: &Scope, by: &Sender) -> Result<(), Denial> {
    if by.subject != scope.owner {
        return Err(Denial::Rule(Refusal::NotPermitted {
            needs: "the owner of the scope",
        }));
    }
    if by.presence < Presence::Person {
        return Err(Denial::Rule(Refusal::NeedsPerson));
    }
    Ok(())
}

/// That the key names somebody. A key that is taken away was checked when it came.
fn checked(key: &GrantKey, wanted: Wanted) -> Result<(), Denial> {
    if matches!(wanted, Wanted::Gone) {
        return Ok(());
    }
    if key.repository.is_some() != (key.role == CoordinationRole::Recipient) {
        return Err(Denial::Contradiction {
            field: "repository",
        });
    }
    for (field, text) in [
        ("subject", Some(key.subject.as_str())),
        ("client", key.client.as_deref()),
        ("repository", key.repository.as_deref()),
    ] {
        if let Some(text) = text {
            checked_name(field, text)?;
            // The list shows a name as it is, so that it can be taken away again.
            if normalize::text(text) != text || text.contains(char::is_control) {
                return Err(Denial::Contradiction { field });
            }
        }
    }
    Ok(())
}

/// That a name is one, is not too long, and holds nothing that the gate holds back.
pub(crate) fn checked_name(field: &'static str, text: &str) -> Result<(), Denial> {
    if text.trim().is_empty() {
        return Err(Denial::Contradiction { field });
    }
    if text.len() > MAX_NAME_BYTES {
        return Err(Denial::Limit {
            what: "bytes in a name",
            most: MAX_NAME_BYTES as u64,
        });
    }
    if let Some(found) = secrets::scan(&normalize::text(text), &SecretRules::default()) {
        return Err(Denial::Withheld {
            detector: found.detector.to_string(),
        });
    }
    Ok(())
}

#[derive(Deserialize)]
struct Row {
    subject: Sub,
    client: String,
    role: CoordinationRole,
    repository: String,
    may_cancel: i64,
    granted_by: Sub,
    granted: UnixSeconds,
}

impl From<Row> for HeldGrant {
    fn from(row: Row) -> Self {
        let named = |text: String| (!text.is_empty()).then_some(text);
        Self {
            key: GrantKey {
                subject: row.subject,
                client: named(row.client),
                role: row.role,
                repository: named(row.repository),
            },
            may_cancel: row.may_cancel == 1,
            granted_by: row.granted_by,
            granted: row.granted,
        }
    }
}

/// How many grants the scope has, and whether this one may cancel, if it is there.
#[derive(Deserialize)]
struct Held {
    #[serde(rename = "count")]
    all: i64,
    this: Option<i64>,
}

fn row_of(scope: &ScopeId, key: &GrantKey) -> Vec<Value> {
    vec![
        Value::from(scope),
        Value::from(key.subject.as_str()),
        Value::from(key.client.as_deref().unwrap_or_default()),
        Value::from(key.role.label()),
        Value::from(key.repository.as_deref().unwrap_or_default()),
    ]
}

async fn held(store: &StoreHandle, scope: &ScopeId, key: &GrantKey) -> Result<Held, Error> {
    let rows: Vec<Held> = store
        .query_consistent(
            "SELECT COUNT(*) AS count, MAX(CASE WHEN subject = ?2 AND client = ?3 AND role = ?4
                 AND repository = ?5 THEN may_cancel END) AS this
             FROM coordination_grant WHERE scope_id = ?1",
            row_of(scope, key),
        )
        .await?;
    rows.into_iter()
        .next()
        .ok_or_else(|| Error::Integrity("the grants of a scope do not count".to_owned()))
}

fn staged(
    scope: &Scope,
    id: &ScopeId,
    before: Option<&Head>,
    by: &Sender,
    key: &GrantKey,
    wanted: Wanted,
    now: UnixSeconds,
) -> Result<TxnBuilder, Error> {
    let mut txn = TxnBuilder::new();
    ScopeRepo::ensure(&mut txn, scope, now);
    stage_head(&mut txn, id, before)?;
    let mut values = row_of(id, key);
    let sql = match wanted {
        Wanted::Held { may_cancel } => {
            values.extend([
                Value::from(may_cancel),
                Value::from(by.subject.as_str()),
                Value::Integer(seconds_to_sql(now)),
            ]);
            "INSERT INTO coordination_grant (scope_id, subject, client, role, repository,
                 may_cancel, granted_by, granted) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT (scope_id, subject, client, role, repository) DO UPDATE
             SET may_cancel = excluded.may_cancel, granted_by = excluded.granted_by,
                 granted = excluded.granted"
        }
        Wanted::Gone => {
            "DELETE FROM coordination_grant WHERE scope_id = ?1 AND subject = ?2
             AND client = ?3 AND role = ?4 AND repository = ?5"
        }
    };
    txn.push(Statement::with_params(sql, values));
    txn.push(DecisionOutbox::stage(
        scope,
        &decision(scope, by, key, wanted),
        now,
    )?);
    Ok(txn)
}

/// The Decision of a change. It says that a client or a repository is named and not
/// which, because no erasure reaches the chain.
fn decision(scope: &Scope, by: &Sender, key: &GrantKey, wanted: Wanted) -> Decision {
    let (kind, code, reason, may_cancel) = match wanted {
        Wanted::Held { may_cancel } => (
            "coordination.grant",
            ReasonCode::CoordinationGrant,
            "a part in the scope's coordination was granted",
            may_cancel,
        ),
        Wanted::Gone => (
            "coordination.revoke",
            ReasonCode::CoordinationRevoke,
            "a part in the scope's coordination was taken away",
            false,
        ),
    };
    Decision::new(
        DecisionId::new(format!("{kind}-{}", uuid::Uuid::now_v7().simple())),
        DecisionKind::new(kind),
        by.subject.clone(),
        Outcome::Allow,
        reason,
    )
    .with_payload(serde_json::json!({
        "scope": scope.to_string(),
        "reason_code": code.label(),
        "subject": key.subject.as_str(),
        "role": key.role.label(),
        "one_client": key.client.is_some(),
        "may_cancel": may_cancel,
    }))
}
