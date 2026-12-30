//! Coordination history that came in an archive (spec 045 B-8, B-11, D-10, D-45).
//!
//! An archived event is stored as an event without a version, sent by whoever imports.
//! So it moves no request, and nothing here makes a request, a finding, a settlement, a
//! grant or a delivery of it. Its bytes are kept as the archive has them. What the
//! archive says of its sender, its time and where it led is a claim, kept beside it.
//!
//! An event is known again by its claimed sender, its source and its id, whichever
//! archive it is in and whoever imports. One that this scope recorded itself is known by
//! the same.

use std::collections::BTreeMap;

use aicortex_types::{CoordinationEvent, Scope, WorkState};
use rahi_ledger::{Decision, DecisionId, DecisionKind, Outcome};
use rahi_store::{Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, UnixSeconds};
use serde::Deserialize;
use serde_json::json;

use crate::coordination_refusal;
use crate::coordination_repo::{
    Head, MAX_ORIGINAL_BYTES, Sender, broken, count, head, held_back, lease_key, project,
    stage_head_by,
};
use crate::decision_key::{DIGEST_ALGORITHM, DecisionKey, DecisionKeyRepo};
use crate::scope_repo::seconds_to_sql;
use crate::{DecisionOutbox, ReasonCode, ScopeId, hex_digest};

/// The most archived events that one scope keeps.
pub const MAX_HISTORY: u64 = 100_000;
/// The most bytes that they take together.
pub const MAX_HISTORY_BYTES: u64 = 256 * 1024 * 1024;
/// The start of the client name under which history is stored. The rest is a digest of
/// the claimed sender, so that two of them can use one source and id.
pub const ARCHIVE_CLIENT: &str = "archive:";
/// The longest name of a sender or a client that is kept.
const MAX_NAME: usize = 256;
/// The kind of the Decision to import into a scope that was erased.
const KIND: &str = "coordination.import";

/// What an archive says of an event.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Claim {
    /// Who sent it.
    pub by: String,
    /// Through which client; empty when it names none.
    pub client: String,
    /// Its number in the scope it is from.
    pub seq: u64,
    /// When it was recorded there.
    pub recorded: u64,
    /// The revision that it led to.
    pub revision: Option<u32>,
    /// The version that it led to.
    pub version: Option<u64>,
    /// Where the work stood then.
    pub work: Option<WorkState>,
}

/// One event of an archive.
#[derive(Clone, Copy, Debug)]
pub struct Archived<'a> {
    /// What it says, read from `original`.
    pub event: &'a CoordinationEvent,
    /// The bytes that it arrived in.
    pub original: &'a [u8],
    /// What the archive says of it.
    pub claim: &'a Claim,
}

/// What became of an archived event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placed {
    /// It is stored with this batch.
    Stored,
    /// It is here already, with the same bytes.
    Known,
    /// Its sender, source and id are here with other bytes.
    Other,
    /// What its request says was erased here.
    Erased,
    /// The gate held it back, which this batch records as a Decision.
    Withheld,
    /// It is larger than an event may be, or the scope keeps no more history.
    OverLimit,
    /// What the archive says of it cannot be kept.
    Unreadable,
}

/// Archived events being written in one transaction.
pub struct HistoryBatch<'a> {
    store: &'a StoreHandle,
    scope: &'a Scope,
    id: ScopeId,
    by: &'a Sender,
    archive: &'a str,
    now: UnixSeconds,
    head: Option<Head>,
    /// What the scope keeps, with this batch.
    kept: u64,
    bytes: u64,
    stored: i64,
    /// The digests of what this batch stores.
    taken: BTreeMap<String, String>,
    txn: TxnBuilder,
}

/// The last erasure of the whole scope, by the id of its Decision, if there was one. It is
/// on record before it removes anything. What was in the scope cannot be recognised after.
/// A scope has one such record at most, by its primary key: a later erasure replaces it.
///
/// # Errors
///
/// The store's error.
pub async fn erasure_of(store: &StoreHandle, scope: &Scope) -> Result<Option<String>, Error> {
    #[derive(Deserialize)]
    struct Erasure {
        decision_id: String,
    }
    let sql = "SELECT decision_id FROM erasure_receipt WHERE scope_id = ?1 AND target = ''";
    let of = vec![Value::from(&ScopeId::of(scope))];
    let rows: Vec<Erasure> = store.query_consistent(sql, of).await?;
    Ok(rows.into_iter().next().map(|row| row.decision_id))
}

/// How many events of an archive a scope keeps.
///
/// # Errors
///
/// The store's error.
pub async fn kept_of(store: &StoreHandle, scope: &Scope, archive: &str) -> Result<u64, Error> {
    #[derive(Deserialize)]
    struct Kept {
        kept: u64,
    }
    let sql = "SELECT COUNT(*) AS kept FROM coordination_history
         WHERE scope_id = ?1 AND archive = ?2";
    let of = vec![Value::from(&ScopeId::of(scope)), Value::from(archive)];
    let rows: Vec<Kept> = store.query_consistent(sql, of).await?;
    Ok(rows.first().map_or(0, |row| row.kept))
}

/// The events of an archive that an import noted, by their place, each with its note.
///
/// # Errors
///
/// The store's error.
pub async fn noted(
    store: &StoreHandle,
    scope: &Scope,
    archive: &str,
    kind: &str,
) -> Result<BTreeMap<String, String>, Error> {
    #[derive(Deserialize)]
    struct Noted {
        record: String,
        note: String,
    }
    let sql = "SELECT record, note FROM import_note
         WHERE scope_id = ?1 AND archive = ?2 AND kind = ?3";
    let of = vec![
        Value::from(&ScopeId::of(scope)),
        Value::from(archive),
        Value::from(kind),
    ];
    let rows: Vec<Noted> = store.query_consistent(sql, of).await?;
    Ok(rows.into_iter().map(|row| (row.record, row.note)).collect())
}

/// Take back what was noted of an event that is stored after all.
#[must_use]
pub fn unnote(scope: &Scope, archive: &str, kind: &str, record: &str) -> Statement {
    Statement::with_params(
        "DELETE FROM import_note
         WHERE scope_id = ?1 AND archive = ?2 AND kind = ?3 AND record = ?4",
        vec![
            Value::from(&ScopeId::of(scope)),
            Value::from(archive),
            Value::from(kind),
            Value::from(record),
        ],
    )
}

/// The lease that whoever writes to a scope's coordination queues for.
#[must_use]
pub fn history_lease(scope: &Scope) -> String {
    lease_key(scope)
}

impl<'a> HistoryBatch<'a> {
    /// Read where the scope stands. The caller has decided that `by` may import.
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] for a scope that is not a project; the store's error.
    pub async fn open(
        store: &'a StoreHandle,
        scope: &'a Scope,
        by: &'a Sender,
        archive: &'a str,
        now: UnixSeconds,
    ) -> Result<Self, Error> {
        #[derive(Deserialize)]
        struct Kept {
            kept: u64,
            bytes: u64,
        }
        project(scope)?;
        let id = ScopeId::of(scope);
        // First, because the guard is on this: what is read after it holds with it.
        let head = head(store, &id).await?;
        let sql = "SELECT COUNT(*) AS kept, COALESCE(SUM(size), 0) AS bytes
             FROM coordination_history WHERE scope_id = ?1";
        let rows: Vec<Kept> = store.query_consistent(sql, vec![Value::from(&id)]).await?;
        let (kept, bytes) = rows.first().map_or((0, 0), |row| (row.kept, row.bytes));
        Ok(Self {
            store,
            scope,
            id,
            by,
            archive,
            now,
            head,
            kept,
            bytes,
            stored: 0,
            taken: BTreeMap::new(),
            txn: TxnBuilder::new(),
        })
    }

    /// Decide about one event, and stage it when it is new.
    ///
    /// # Errors
    ///
    /// The store's error, and that of a Decision that is not made.
    pub async fn take(&mut self, sent: Archived<'_>) -> Result<Placed, Error> {
        #[derive(Deserialize)]
        struct Here {
            erased: i64,
            own: Option<i64>,
            history: Option<i64>,
        }
        let Archived {
            event,
            original,
            claim,
        } = sent;
        if original.len() > MAX_ORIGINAL_BYTES {
            return Ok(Placed::OverLimit);
        }
        if !claim.is_kept() {
            return Ok(Placed::Unreadable);
        }
        let identity = event.identity();
        let parts = event.payload().parts();
        let request = parts.request.as_ref();
        let rows: Vec<Here> = self
            .store
            .query_consistent(
                "SELECT EXISTS (SELECT 1 FROM coordination_request
                         WHERE scope_id = ?1 AND request_id = ?6 AND erased IS NOT NULL)
                     OR EXISTS (SELECT 1 FROM coordination_event WHERE scope_id = ?1
                         AND request_id = ?6 AND kind = 'content-erased') AS erased,
                     (SELECT COALESCE(o.bytes = ?7, 0) FROM coordination_event e
                         LEFT JOIN coordination_object o
                             ON o.scope_id = e.scope_id AND o.object_id = e.original
                         WHERE e.scope_id = ?1 AND e.subject = ?2 AND e.client = ?3
                             AND e.source = ?4 AND e.event_id = ?5) AS own,
                     (SELECT o.bytes = ?7 FROM coordination_history h
                         JOIN coordination_object o
                             ON o.scope_id = h.scope_id AND o.object_id = h.original
                         WHERE h.scope_id = ?1 AND h.said_by = ?2 AND h.said_client = ?3
                             AND h.source = ?4 AND h.event_id = ?5) AS history",
                vec![
                    Value::from(&self.id),
                    Value::from(claim.by.as_str()),
                    Value::from(claim.client.as_str()),
                    Value::from(identity.source.as_str()),
                    Value::from(identity.id.as_str()),
                    Value::from(request.map(|one| one.id.as_str().to_owned())),
                    Value::from(original),
                ],
            )
            .await?;
        let here = rows.first().ok_or_else(broken)?;
        if here.erased == 1 {
            return Ok(Placed::Erased);
        }
        if let Some(same) = here.own.or(here.history) {
            return Ok(if same == 1 {
                Placed::Known
            } else {
                Placed::Other
            });
        }
        let digest = hex_digest(original);
        let name = json!([claim.by, claim.client, identity.source, identity.id]).to_string();
        if let Some(taken) = self.taken.get(&name) {
            return Ok(if *taken == digest {
                Placed::Known
            } else {
                Placed::Other
            });
        }
        let Ok(said) = serde_json::from_slice(original) else {
            return Ok(Placed::Unreadable);
        };
        let read = serde_json::to_value(event).map_err(|_| broken())?;
        let names = json!([claim.by, claim.client]);
        if let Some(detector) = held_back([&said, &read, &names]) {
            let (scope, by) = (self.scope, self.by);
            let refusal = coordination_refusal::staged(scope, by, original, &detector, self.now)?;
            for statement in refusal.into_statements() {
                self.txn.push(statement);
            }
            return Ok(Placed::Withheld);
        }
        let size = original.len() as u64;
        if self.kept >= MAX_HISTORY || self.bytes.saturating_add(size) > MAX_HISTORY_BYTES {
            return Ok(Placed::OverLimit);
        }
        self.stage(sent, &digest)?;
        self.kept += 1;
        self.bytes += size;
        self.taken.insert(name, digest);
        Ok(Placed::Stored)
    }

    fn stage(&mut self, sent: Archived<'_>, digest: &str) -> Result<(), Error> {
        let Archived {
            event,
            original,
            claim,
        } = sent;
        let before = self.head.as_ref().map_or(0, |head| head.seq);
        self.stored += 1;
        let seq = before.checked_add(self.stored).ok_or_else(broken)?;
        let object = uuid::Uuid::now_v7().to_string();
        let sender = json!([claim.by, claim.client]).to_string();
        let client = format!("{ARCHIVE_CLIENT}{}", hex_digest(sender.as_bytes()));
        let parts = event.payload().parts();
        let identity = event.identity();
        let number = |value: Option<u64>| {
            value.map_or(Ok(Value::Null), |one| count(one).map(Value::Integer))
        };
        let mut stage = |sql: &'static str, with: Vec<Value>| {
            let mut values = vec![Value::from(&self.id)];
            values.extend(with);
            self.txn.push(Statement::with_params(sql, values));
        };
        stage(
            "INSERT INTO coordination_object (scope_id, object_id, kind, bytes, algorithm, digest)
             VALUES (?1, ?2, 'original', ?3, 'sha256', ?4)",
            vec![
                Value::from(object.as_str()),
                Value::from(original),
                Value::from(digest),
            ],
        );
        stage(
            "INSERT INTO coordination_event (scope_id, seq, subject, client, source, event_id,
                 kind, conversation, request_id, revision, run, original, recorded, archived)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 1)",
            vec![
                Value::Integer(seq),
                Value::from(self.by.subject.as_str()),
                Value::from(client),
                Value::from(identity.source.as_str()),
                Value::from(identity.id.as_str()),
                Value::from(parts.kind.label()),
                Value::from(parts.conversation.as_str()),
                Value::from(parts.request.as_ref().map(|one| one.id.as_str().to_owned())),
                number(parts.request.as_ref().map(|one| one.revision.get().into()))?,
                Value::from(parts.run.as_ref().map(|run| run.as_str().to_owned())),
                Value::from(object.as_str()),
                Value::Integer(seconds_to_sql(self.now)),
            ],
        );
        stage(
            "INSERT INTO coordination_history (scope_id, seq, archive, said_by, said_client,
                 source, event_id, said_seq, said_recorded, said_revision, said_version,
                 said_work, size, original)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            vec![
                Value::Integer(seq),
                Value::from(self.archive),
                Value::from(claim.by.as_str()),
                Value::from(claim.client.as_str()),
                Value::from(identity.source.as_str()),
                Value::from(identity.id.as_str()),
                number(Some(claim.seq))?,
                number(Some(claim.recorded))?,
                number(claim.revision.map(u64::from))?,
                number(claim.version)?,
                Value::from(claim.work.map(|work| work.label().to_owned())),
                number(Some(original.len() as u64))?,
                Value::from(object.as_str()),
            ],
        );
        Ok(())
    }

    /// Whether this batch stores an event.
    #[must_use]
    pub const fn stores(&self) -> bool {
        self.stored > 0
    }

    /// Record that a person decided to import into this scope though it was erased. The
    /// chain gets a digest of the archive's own under a key that goes with the scope.
    /// Nothing is recorded while this batch stores no event: nothing is imported then.
    ///
    /// # Errors
    ///
    /// The error of making a key, or a Decision that does not serialize.
    pub fn decide_again(&mut self) -> Result<(), Error> {
        if !self.stores() {
            return Ok(());
        }
        let key = DecisionKey::mint()?;
        DecisionKeyRepo::stage(&mut self.txn, self.scope, &key, None, self.now);
        let decision = Decision::new(
            DecisionId::new(format!("{KIND}-{}", uuid::Uuid::now_v7().simple())),
            DecisionKind::new(KIND),
            self.by.subject.clone(),
            Outcome::Allow,
            "coordination history was imported into a scope that had been erased",
        )
        .with_payload(json!({
            "scope": self.scope.to_string(),
            "reason_code": ReasonCode::CoordinationImport.label(),
            "archive": {
                "digest": key.digest(self.archive.as_bytes()),
                "algorithm": DIGEST_ALGORITHM,
                "key_id": key.id().as_str(),
            },
        }));
        self.txn
            .push(DecisionOutbox::stage(self.scope, &decision, self.now)?);
        Ok(())
    }

    /// The statements, which commit only while the scope stands where it was read. None
    /// when there is nothing to write.
    ///
    /// # Errors
    ///
    /// [`Error::Integrity`] for a head that has no next number.
    pub fn into_statements(self) -> Result<Vec<Statement>, Error> {
        if self.txn.is_empty() {
            return Ok(Vec::new());
        }
        let mut txn = TxnBuilder::new();
        // A refusal alone makes the head too, with no event: its key is kept only while
        // the scope has one (D-38).
        stage_head_by(&mut txn, &self.id, self.head.as_ref(), self.stored)?;
        let mut statements = txn.into_statements();
        statements.extend(self.txn.into_statements());
        Ok(statements)
    }
}

impl Claim {
    /// Whether this can be kept: names of a sane form, and numbers that the store holds.
    fn is_kept(&self) -> bool {
        let name = |name: &str| name.len() <= MAX_NAME && !name.chars().any(char::is_control);
        let number = |number: u64| count(number).is_ok();
        !self.by.is_empty()
            && name(&self.by)
            && name(&self.client)
            && number(self.seq)
            && number(self.recorded)
            && self.version.is_none_or(number)
            && self.version.is_some() == self.work.is_some()
    }
}
