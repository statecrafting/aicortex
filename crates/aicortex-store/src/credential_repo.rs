//! Credentials for outside sources, sealed at rest (spec 065).
//!
//! A source credential is something its owner was issued elsewhere, such as an
//! app password for a mail account. It authenticates this cell to that
//! service and never authenticates anyone to this cell, so there is no
//! username, no hash and nothing here that a presented value is compared with
//! (B-1).
//!
//! The secret is sealed with AES-256-GCM before it becomes a parameter of any
//! statement, so the store, its log and its backups hold only the sealed
//! bytes (B-2). The key arrives as a [`SealingKey`], which this crate never
//! generates, stores or logs (B-3, FR-001).
//!
//! Opening one takes a [`RunOpener`]: the ingest runner's [`OpenerGrant`]
//! together with a run that its scope's owner started (B-5).
//!
//! Of the Decisions of B-7, only a reseal's is made here (065 D-12). No write,
//! deletion or opening for a run is ledgered by this module. Writes and
//! deletions are staged into the caller's transaction so that the Decision can
//! commit with them. No caller of those outside the tests exists, and none may
//! be added without it.

use core::fmt;
use core::sync::atomic::{AtomicBool, Ordering};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use aicortex_types::{Scope, SourceSystem};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use rahi_ledger::{Decision, DecisionId, DecisionKind, Outcome};
use rahi_store::{Migration, Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::{Error, Sub, UnixSeconds};
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::rand::{SecureRandom, SystemRandom};
use serde::Deserialize;
use zeroize::Zeroizing;

use crate::scope_repo::seconds_to_sql;
use crate::{DecisionOutbox, ReadStore, ReasonCode, ScopeId, ScopeRepo, scope_keys_after};

/// The schema version of `source_credentials` (065 section 2).
pub const VERSION: u32 = crate::curation_tables::CURATION_VERSION + 1;

/// The longest secret stored, in bytes (065 D-13).
pub const MAX_SECRET_BYTES: usize = 4096;

/// The longest label, in bytes (065 D-13).
pub const MAX_LABEL_BYTES: usize = 128;

/// The most credentials one reseal transaction rewrites (B-8).
///
/// A full batch of the longest secrets stays below the pinned engine's 2 MiB
/// log entry, the same ceiling [`crate::MAX_ACCOUNTED_ERASURE_BATCH`] keeps.
pub const MAX_RESEAL_BATCH: u32 = 100;

/// What a [`SourceSecret`] prints, whatever it holds (FR-004).
const REDACTED: &str = "[redacted source secret]";

/// The first field of the authenticated data, so that a later layout cannot
/// be mistaken for this one.
const AAD_DOMAIN: &[u8] = b"aicortex source credential v1";

/// Create `source_credentials` (B-1).
///
/// `credential_id` is random and says nothing about the row. It is what a
/// Decision will name, so that a label never enters the chain (065 D-13).
///
/// Not declared additive: an older binary that erases a scope would leave its
/// credentials behind (B-6), the reason 032's migration gives for its keys.
#[must_use]
pub fn migration() -> Migration {
    Migration::new(
        VERSION,
        "aicortex source credentials",
        "CREATE TABLE source_credentials (
            scope_id TEXT NOT NULL REFERENCES scope(scope_id),
            source_id TEXT NOT NULL,
            label TEXT NOT NULL,
            credential_id TEXT NOT NULL UNIQUE,
            nonce BLOB NOT NULL,
            sealed BLOB NOT NULL,
            key_id TEXT NOT NULL,
            created INTEGER NOT NULL,
            rotated INTEGER,
            PRIMARY KEY (scope_id, source_id, label)
        );
        CREATE INDEX source_credentials_key
            ON source_credentials (key_id, scope_id, source_id, label);",
    )
}

/// Why a stored credential could not be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CredentialError {
    /// The sealed value does not belong to this row, or was altered (FR-002).
    Tampered,
    /// The value is sealed under another key-encryption key (B-3).
    KeyMismatch,
    /// No run that is going on, started by its scope's owner, has this id (B-5).
    NoRun,
    /// Whoever asked holds no [`OpenerGrant`] (065 D-16).
    NoGrant,
    /// The store refused or failed.
    Store(Error),
}

impl CredentialError {
    /// The stable code the spec names, or the store error's kind.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Tampered => "credential_tampered",
            Self::KeyMismatch => "credential_key_mismatch",
            Self::NoRun => "credential_no_run",
            Self::NoGrant => "credential_no_grant",
            Self::Store(error) => error.kind(),
        }
    }
}

impl fmt::Display for CredentialError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(error) => error.fmt(f),
            Self::Tampered | Self::KeyMismatch | Self::NoRun | Self::NoGrant => {
                f.write_str(self.code())
            }
        }
    }
}

impl core::error::Error for CredentialError {}

impl From<Error> for CredentialError {
    fn from(error: Error) -> Self {
        Self::Store(error)
    }
}

/// The kind of the Decision a reseal leaves for each credential (B-7).
const KIND_RESEAL: &str = "credential.reseal";

/// A credential in the clear, held only in memory (B-5).
///
/// It prints a fixed redaction and implements neither `Serialize` nor
/// `Clone`, so it cannot reach a log line, a response or a second buffer by
/// accident. Its buffer is zeroed on drop, its spare capacity included.
pub struct SourceSecret(Zeroizing<Vec<u8>>);

impl SourceSecret {
    /// Take ownership of a secret the scope's owner supplied.
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] when it is empty or longer than
    /// [`MAX_SECRET_BYTES`]. The message never quotes it.
    pub fn new(bytes: Vec<u8>) -> Result<Self, Error> {
        let secret = Self(Zeroizing::new(bytes));
        if secret.0.is_empty() || secret.0.len() > MAX_SECRET_BYTES {
            return Err(Error::Validation(format!(
                "a source secret holds between 1 and {MAX_SECRET_BYTES} bytes"
            )));
        }
        Ok(secret)
    }

    /// The secret itself, for the one call that presents it to its service.
    #[must_use]
    pub fn expose(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for SourceSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

impl fmt::Display for SourceSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

/// The name that tells two accounts of one source apart (B-1).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct CredentialLabel(String);

impl CredentialLabel {
    /// Validate a label (065 D-13).
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] when it is empty, padded, longer than
    /// [`MAX_LABEL_BYTES`], or holds a control character.
    pub fn new(label: impl Into<String>) -> Result<Self, Error> {
        let label = label.into();
        if label.is_empty()
            || label.len() > MAX_LABEL_BYTES
            || label.trim() != label
            || label.chars().any(char::is_control)
        {
            return Err(Error::Validation(format!(
                "a credential label holds 1 to {MAX_LABEL_BYTES} bytes, unpadded, with no \
                 control character"
            )));
        }
        Ok(Self(label))
    }

    /// The label as it is stored.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A data key derived from one key-encryption key (B-2, B-3).
///
/// Injected by the caller (FR-001). The key-encryption key itself is not
/// kept: only the derived key and the public key id are.
pub struct SealingKey {
    key: LessSafeKey,
    id: String,
}

impl SealingKey {
    /// Derive the data key: HKDF-SHA256 over the key-encryption key, with the
    /// key id as info.
    ///
    /// # Errors
    ///
    /// [`Error::Config`] when `kek` is not 32 bytes. The message never quotes
    /// it.
    pub fn derive(kek: &[u8]) -> Result<Self, Error> {
        let refused = || Error::Config("a credential key is exactly 32 bytes".to_owned());
        if kek.len() != 32 {
            return Err(refused());
        }
        let digest = ring::digest::digest(&ring::digest::SHA256, kek);
        let id = digest.as_ref().get(..8).ok_or_else(refused)?;
        let info = [id];
        let prk = ring::hkdf::Salt::new(ring::hkdf::HKDF_SHA256, &[]).extract(kek);
        let okm = prk.expand(&info, &AES_256_GCM).map_err(|_| refused())?;
        Ok(Self {
            key: LessSafeKey::new(UnboundKey::from(okm)),
            id: crate::webhook_tables::hex(id),
        })
    }

    /// Derive the data key from a key-encryption key in base64, the form a
    /// deployment sets it in (B-3). The decoded key is zeroed.
    ///
    /// # Errors
    ///
    /// [`Error::Config`] when `text` is not 32 bytes in padded base64. The
    /// message never quotes it.
    pub fn from_base64(text: &str) -> Result<Self, Error> {
        // Reserved whole, so that decoding leaves no copy behind.
        let mut kek = Zeroizing::new(Vec::with_capacity(48));
        if text.len() == 44 {
            STANDARD
                .decode_vec(text, &mut kek)
                .map_err(|_| Error::Config("a credential key is not base64".to_owned()))?;
        }
        Self::derive(&kek)
    }

    /// The key id: the first 8 bytes of SHA-256 over the key, in hex (B-3).
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Seal `secret` for one row under a fresh random nonce (B-2).
    fn seal(&self, row: &Place<'_>, secret: &SourceSecret) -> Result<Sealed, Error> {
        let failed = || Error::Integrity("a source secret could not be sealed".to_owned());
        let mut nonce = [0; NONCE_LEN];
        SystemRandom::new().fill(&mut nonce).map_err(|_| failed())?;
        // Reserved whole, so that appending the tag cannot reallocate and
        // leave a copy of the plaintext behind.
        let mut bytes = Vec::with_capacity(secret.0.len() + AES_256_GCM.tag_len());
        bytes.extend_from_slice(&secret.0);
        self.key
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(row.aad(&self.id)),
                &mut bytes,
            )
            .map_err(|_| failed())?;
        Ok(Sealed {
            nonce: nonce.to_vec(),
            bytes,
        })
    }

    /// Open one row's value, refusing another key's before trying it (B-3).
    fn open(
        &self,
        row: &Place<'_>,
        key_id: &str,
        sealed: Sealed,
    ) -> Result<SourceSecret, CredentialError> {
        if key_id != self.id {
            return Err(CredentialError::KeyMismatch);
        }
        let nonce = Nonce::try_assume_unique_for_key(&sealed.nonce)
            .map_err(|_| CredentialError::Tampered)?;
        // Opened in place, so the secret is only ever in this one buffer.
        let mut secret = SourceSecret(Zeroizing::new(sealed.bytes));
        let length = self
            .key
            .open_in_place(nonce, Aad::from(row.aad(&self.id)), &mut secret.0)
            .map_err(|_| CredentialError::Tampered)?
            .len();
        secret.0.truncate(length);
        Ok(secret)
    }
}

impl fmt::Debug for SealingKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SealingKey")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// A sealed value and the nonce it was sealed under.
struct Sealed {
    nonce: Vec<u8>,
    bytes: Vec<u8>,
}

/// What the ingest runner holds and nothing else can get (B-5, 065 D-16).
///
/// A process gives out one, when the cell is composed. It opens nothing by
/// itself: it is half of what a [`RunOpener`] takes. It cannot be copied or
/// built:
///
/// ```compile_fail,E0599
/// let grant = aicortex_store::OpenerGrant::take().unwrap();
/// let second = grant.clone();
/// ```
///
/// ```compile_fail,E0423
/// let _ = aicortex_store::OpenerGrant(());
/// ```
#[derive(Debug)]
pub struct OpenerGrant(());

impl OpenerGrant {
    /// The grant, the first time this is called in a process, and nothing
    /// after that.
    #[must_use]
    pub fn take() -> Option<Self> {
        static TAKEN: AtomicBool = AtomicBool::new(false);
        (!TAKEN.swap(true, Ordering::AcqRel)).then_some(Self(()))
    }
}

/// The right to open credentials for one run (B-5, 065 D-16).
///
/// It takes the runner's [`OpenerGrant`], and a run that is going on and that
/// the owner of its scope started. It reaches that run's scope and source and
/// nothing else, and it stops working when the run ends.
///
/// Knowing a run's id is not enough:
///
/// ```compile_fail,E0061
/// async fn open(store: &rahi_store::StoreHandle) {
///     let _ = aicortex_store::RunOpener::for_run(store, "a run").await;
/// }
/// ```
///
/// ```compile_fail,E0451
/// let _ = aicortex_store::RunOpener {
///     run_id: String::new(),
///     scope_id: String::new(),
///     source_id: String::new(),
/// };
/// ```
#[derive(Debug)]
pub struct RunOpener {
    run_id: String,
    scope_id: String,
    source_id: String,
}

#[derive(Deserialize)]
struct RunRow {
    scope_id: String,
    source_id: String,
}

impl RunOpener {
    /// The right to open credentials for the run `run_id`.
    ///
    /// # Errors
    ///
    /// [`CredentialError::NoRun`] when no such run is going on, or someone
    /// other than its scope's owner started it, and the store's error.
    pub async fn for_run(
        _grant: &OpenerGrant,
        store: &StoreHandle,
        run_id: &str,
    ) -> Result<Self, CredentialError> {
        Self::going_on(store, run_id).await
    }

    async fn going_on(store: &StoreHandle, run_id: &str) -> Result<Self, CredentialError> {
        let rows: Vec<RunRow> = store
            .query_consistent(
                "SELECT ingest_run.scope_id, ingest_run.source_id FROM ingest_run
                 JOIN scope ON scope.scope_id = ingest_run.scope_id
                 WHERE ingest_run.run_id = ?1 AND ingest_run.state = 'running'
                 AND ingest_run.started_by = scope.owner",
                vec![Value::from(run_id)],
            )
            .await?;
        let run = rows.into_iter().next().ok_or(CredentialError::NoRun)?;
        Ok(Self {
            run_id: run_id.to_owned(),
            scope_id: run.scope_id,
            source_id: run.source_id,
        })
    }
}

/// The row a sealed value belongs to.
struct Place<'a> {
    scope_id: &'a str,
    source_id: &'a str,
    label: &'a str,
}

impl Place<'_> {
    /// The authenticated data that binds a value to its row and key (B-2).
    ///
    /// Each field is preceded by its length, so no two rows share an encoding.
    fn aad(&self, key_id: &str) -> Vec<u8> {
        let mut aad = AAD_DOMAIN.to_vec();
        for field in [self.scope_id, self.source_id, self.label, key_id] {
            let length = u64::try_from(field.len()).unwrap_or(u64::MAX);
            aad.extend_from_slice(&length.to_be_bytes());
            aad.extend_from_slice(field.as_bytes());
        }
        aad
    }
}

/// What a listing says about a credential, and all it says (B-4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CredentialInfo {
    /// The opaque id a ledger Decision names it by (065 D-8).
    pub id: String,
    /// The adapter it unlocks.
    pub source: SourceSystem,
    /// Which account of that source.
    pub label: CredentialLabel,
    /// The key it is sealed under.
    pub key_id: String,
    /// When the owner first supplied it.
    pub created: UnixSeconds,
    /// When the owner last replaced it, if ever (065 D-13).
    pub rotated: Option<UnixSeconds>,
}

/// The account a credential is for: a scope holds at most one for each (B-1).
#[derive(Clone, Copy, Debug)]
pub struct CredentialAccount<'a> {
    /// The scope that owns it.
    pub scope: &'a Scope,
    /// The adapter it unlocks.
    pub source: &'a SourceSystem,
    /// Which account of that source.
    pub label: &'a CredentialLabel,
}

/// What [`CredentialRepo::put`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WrittenCredential {
    /// The credential's opaque id (065 D-8).
    pub id: String,
    /// Whether it took the place of an earlier secret, whose id it keeps.
    pub replaced: bool,
}

/// How often a write starts again when the credential changed under it.
const ATTEMPTS: u32 = 3;

fn changed_meanwhile() -> Error {
    Error::Conflict("the credential changed meanwhile; try again".to_owned())
}

/// A new opaque id, 16 random bytes in hex (065 D-13).
fn new_id() -> Result<String, Error> {
    let mut id = [0; 16];
    SystemRandom::new()
        .fill(&mut id)
        .map_err(|_| Error::Integrity("a credential id could not be drawn".to_owned()))?;
    Ok(crate::webhook_tables::hex(&id))
}

/// What an owner does to a credential, each recorded as a Decision (B-7).
#[derive(Clone, Copy)]
enum Change {
    Write,
    Replace,
    Delete,
}

impl Change {
    /// The Decision of this change. It names the credential by its id and
    /// carries neither its label nor anything about its secret.
    fn decision(self, scope: &Scope, by: &Sub, source: &str, id: &str, key_id: &str) -> Decision {
        let (kind, code, reason) = match self {
            Self::Write => (
                "credential.write",
                ReasonCode::CredentialWrite,
                "a source credential was supplied",
            ),
            Self::Replace => (
                "credential.replace",
                ReasonCode::CredentialReplace,
                "a source credential was replaced",
            ),
            Self::Delete => (
                "credential.delete",
                ReasonCode::CredentialDelete,
                "a source credential was deleted",
            ),
        };
        Decision::new(
            DecisionId::new(format!("{kind}-{}", uuid::Uuid::now_v7().simple())),
            DecisionKind::new(kind),
            by.clone(),
            Outcome::Allow,
            reason,
        )
        .with_payload(serde_json::json!({
            "scope": scope.to_string(),
            "reason_code": code.label(),
            "source_id": source,
            "credential_id": id,
            "key_id": key_id,
        }))
    }
}

#[derive(Deserialize)]
struct IdRow {
    credential_id: String,
    source_id: String,
    key_id: String,
}

/// What a reseal did (B-8).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Resealed {
    /// Credentials now sealed under the current key.
    pub resealed: u64,
    /// Credentials the previous key could not open, left as they were.
    pub tampered: u64,
}

#[derive(Deserialize)]
struct SealedRow {
    scope_id: String,
    source_id: String,
    label: String,
    nonce: Vec<u8>,
    sealed: Vec<u8>,
    key_id: String,
    credential_id: String,
}

/// Credentials by the key they are sealed under (AC-3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyCounts {
    /// How many each key id seals.
    pub by_key: BTreeMap<String, u64>,
    /// False when the time budget ran out, so the counts are a lower bound.
    pub complete: bool,
}

/// Scopes read in one page of [`CredentialRepo::counts_by_key`].
const SCOPE_PAGE: u32 = 100;

#[derive(Deserialize)]
struct KeyCount {
    key_id: String,
    count: u64,
}

#[derive(Deserialize)]
struct InfoRow {
    credential_id: String,
    source_id: String,
    label: String,
    key_id: String,
    created: i64,
    rotated: Option<i64>,
}

impl TryFrom<InfoRow> for CredentialInfo {
    type Error = Error;

    fn try_from(row: InfoRow) -> Result<Self, Error> {
        let time = |seconds: i64| {
            u64::try_from(seconds)
                .map(UnixSeconds::new)
                .map_err(|_| Error::Integrity("a credential holds a negative time".to_owned()))
        };
        Ok(Self {
            id: row.credential_id,
            source: SourceSystem::new(row.source_id)?,
            label: CredentialLabel::new(row.label)?,
            key_id: row.key_id,
            created: time(row.created)?,
            rotated: row.rotated.map(time).transpose()?,
        })
    }
}

/// The `source_credentials` table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CredentialRepo;

impl CredentialRepo {
    /// Seal `secret` and keep it for `account`, replacing any earlier one (B-1,
    /// B-8). `by` is recorded as the one who supplied it, in the same
    /// transaction (B-7).
    ///
    /// # Errors
    ///
    /// [`Error::Integrity`] when the system has no entropy for the nonce or the
    /// id, [`Error::Conflict`] when the credential kept changing meanwhile, and
    /// the store's error. Then nothing was kept and nothing recorded.
    pub async fn put(
        store: &StoreHandle,
        account: &CredentialAccount<'_>,
        secret: &SourceSecret,
        key: &SealingKey,
        by: &Sub,
        now: UnixSeconds,
    ) -> Result<WrittenCredential, Error> {
        let scope_id = ScopeId::of(account.scope);
        let (source, label) = (account.source.as_str(), account.label.as_str());
        for _ in 0..ATTEMPTS {
            let found: Vec<IdRow> = store
                .query_consistent(
                    "SELECT credential_id, source_id, key_id FROM source_credentials
                     WHERE scope_id = ?1 AND source_id = ?2 AND label = ?3",
                    vec![
                        Value::from(&scope_id),
                        Value::from(source),
                        Value::from(label),
                    ],
                )
                .await?;
            let earlier = found.into_iter().next().map(|row| row.credential_id);
            let replaced = earlier.is_some();
            let id = earlier.map_or_else(new_id, Ok)?;
            let place = Place {
                scope_id: scope_id.as_str(),
                source_id: source,
                label,
            };
            let sealed = key.seal(&place, secret)?;
            let change = if replaced {
                Change::Replace
            } else {
                Change::Write
            };
            let decision = change.decision(account.scope, by, source, &id, key.id());
            let recorded = DecisionOutbox::stage_if(
                account.scope,
                &decision,
                now,
                "EXISTS (SELECT 1 FROM source_credentials
                         WHERE scope_id = ?1 AND credential_id = ?5 AND nonce = ?6)",
                vec![Value::from(id.as_str()), Value::Blob(sealed.nonce.clone())],
            )?;
            // Nothing is written when the row came or went since it was read.
            let sql = if replaced {
                "UPDATE source_credentials
                 SET nonce = ?4, sealed = ?5, key_id = ?6, rotated = ?7
                 WHERE scope_id = ?1 AND source_id = ?2 AND label = ?3 AND credential_id = ?8"
            } else {
                "INSERT INTO source_credentials
                     (scope_id, source_id, label, nonce, sealed, key_id, created, credential_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT (scope_id, source_id, label) DO NOTHING"
            };
            let mut txn = TxnBuilder::new();
            ScopeRepo::ensure(&mut txn, account.scope, now);
            txn.push(Statement::with_params(
                sql,
                vec![
                    Value::from(&scope_id),
                    Value::from(source),
                    Value::from(label),
                    Value::Blob(sealed.nonce),
                    Value::Blob(sealed.bytes),
                    Value::from(key.id()),
                    Value::Integer(seconds_to_sql(now)),
                    Value::from(id.as_str()),
                ],
            ));
            txn.push(recorded);
            let results = store.txn(txn.into_statements()).await?;
            if results.last().is_some_and(|last| last.rows_affected == 1) {
                return Ok(WrittenCredential { id, replaced });
            }
        }
        Err(changed_meanwhile())
    }

    /// Delete the scope's credential `id`, recorded as `by`'s act in the same
    /// transaction (B-6, B-7). False when the scope holds none by that id.
    ///
    /// # Errors
    ///
    /// [`Error::Conflict`] when the credential kept changing meanwhile, and the
    /// store's error. Then it is still held and nothing was recorded.
    pub async fn delete(
        store: &StoreHandle,
        scope: &Scope,
        id: &str,
        by: &Sub,
        now: UnixSeconds,
    ) -> Result<bool, Error> {
        let scope_id = ScopeId::of(scope);
        for _ in 0..ATTEMPTS {
            let found: Vec<IdRow> = store
                .query_consistent(
                    "SELECT credential_id, source_id, key_id FROM source_credentials
                     WHERE scope_id = ?1 AND credential_id = ?2",
                    vec![Value::from(&scope_id), Value::from(id)],
                )
                .await?;
            let Some(row) = found.into_iter().next() else {
                return Ok(false);
            };
            let decision = Change::Delete.decision(scope, by, &row.source_id, id, &row.key_id);
            // The Decision goes first, while the row it is about still exists,
            // and both ask for the key it names.
            let recorded = DecisionOutbox::stage_if(
                scope,
                &decision,
                now,
                "EXISTS (SELECT 1 FROM source_credentials
                         WHERE scope_id = ?1 AND credential_id = ?5 AND key_id = ?6)",
                vec![Value::from(id), Value::from(row.key_id.as_str())],
            )?;
            let deleted = Statement::with_params(
                "DELETE FROM source_credentials
                 WHERE scope_id = ?1 AND credential_id = ?2 AND key_id = ?3",
                vec![
                    Value::from(&scope_id),
                    Value::from(id),
                    Value::from(row.key_id.as_str()),
                ],
            );
            let results = store.txn(vec![recorded, deleted]).await?;
            if results.last().is_some_and(|last| last.rows_affected == 1) {
                return Ok(true);
            }
        }
        Err(changed_meanwhile())
    }

    /// The scope's credentials, without anything sealed (B-4).
    ///
    /// # Errors
    ///
    /// The store's error, or [`Error::Integrity`] or [`Error::Validation`]
    /// when a row holds what this crate would not have written.
    pub async fn list(store: &StoreHandle, scope: &Scope) -> Result<Vec<CredentialInfo>, Error> {
        let rows: Vec<InfoRow> = store
            .query_consistent(
                "SELECT credential_id, source_id, label, key_id, created, rotated FROM source_credentials
                 WHERE scope_id = ?1 ORDER BY source_id, label",
                vec![Value::from(&ScopeId::of(scope))],
            )
            .await?;
        rows.into_iter().map(CredentialInfo::try_from).collect()
    }

    /// Open one credential for the run `opener` was made for (B-5).
    ///
    /// The scope and the source are the run's own. The opening is not yet
    /// recorded as B-7 requires (065 D-12), so no production path may call
    /// this until it is.
    ///
    /// # Errors
    ///
    /// [`CredentialError::NoRun`] when the run has ended since,
    /// [`CredentialError::KeyMismatch`] when the row names another key,
    /// [`CredentialError::Tampered`] when the value does not verify for this
    /// row, and the store's error.
    pub async fn open(
        store: &StoreHandle,
        opener: &RunOpener,
        label: &CredentialLabel,
        key: &SealingKey,
    ) -> Result<Option<SourceSecret>, CredentialError> {
        let RunOpener {
            run_id,
            scope_id,
            source_id,
        } = RunOpener::going_on(store, &opener.run_id).await?;
        let rows: Vec<SealedRow> = store
            .query_consistent(
                "SELECT scope_id, source_id, label, nonce, sealed, key_id, credential_id
                 FROM source_credentials
                 WHERE scope_id = ?1 AND source_id = ?2 AND label = ?3
                 AND EXISTS (SELECT 1 FROM ingest_run
                             WHERE scope_id = ?1 AND run_id = ?4 AND state = 'running')",
                vec![
                    Value::from(scope_id),
                    Value::from(source_id),
                    Value::from(label.as_str()),
                    Value::from(run_id),
                ],
            )
            .await?;
        rows.into_iter()
            .next()
            .map(|row| row.unseal(key).map(|(secret, _)| secret))
            .transpose()
    }

    /// How many credentials are sealed under each key id (AC-3), read one scope
    /// at a time. It reads no sealed value and names no scope.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn counts_by_key(
        store: &impl ReadStore,
        budget: Duration,
    ) -> Result<KeyCounts, Error> {
        let started = Instant::now();
        let mut counts = KeyCounts {
            by_key: BTreeMap::new(),
            complete: true,
        };
        let mut after: Option<String> = None;
        loop {
            let page = scope_keys_after(store, after.as_deref(), SCOPE_PAGE).await?;
            for scope_id in &page {
                if started.elapsed() >= budget {
                    counts.complete = false;
                    return Ok(counts);
                }
                let rows: Vec<KeyCount> = store
                    .query(
                        "SELECT key_id, COUNT(*) AS count FROM source_credentials
                         WHERE scope_id = ?1 GROUP BY key_id",
                        vec![Value::from(scope_id.as_str())],
                    )
                    .await?;
                for row in rows {
                    *counts.by_key.entry(row.key_id).or_default() += row.count;
                }
            }
            let Some(last) = page.into_iter().next_back() else {
                return Ok(counts);
            };
            after = Some(last);
        }
    }

    /// Reseal every credential under `previous` with `current` (B-8).
    ///
    /// It crosses scopes, because the key is the deployment's; it returns
    /// counts only. Each batch is one transaction, and the work left is
    /// whatever still names the previous key, so an interrupted pass is
    /// finished by calling this again and a resealed row is not touched
    /// twice. An update names the nonce it read: a secret its owner replaced
    /// meanwhile is left alone. Each credential resealed is one Decision in the
    /// same transaction, made by `by` (B-7).
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] when `batch` is not between 1 and
    /// [`MAX_RESEAL_BATCH`], and the store's error. Batches already committed
    /// stay committed.
    pub async fn reseal(
        store: &StoreHandle,
        current: &SealingKey,
        previous: &SealingKey,
        batch: u32,
        by: &Sub,
        now: UnixSeconds,
    ) -> Result<Resealed, Error> {
        if batch == 0 || batch > MAX_RESEAL_BATCH {
            return Err(Error::Validation(format!(
                "a reseal batch of {batch} is not between 1 and {MAX_RESEAL_BATCH}"
            )));
        }
        let mut report = Resealed::default();
        if current.id == previous.id {
            return Ok(report);
        }
        // The cursor steps over rows that do not open, which keep their key.
        let mut after = (String::new(), String::new(), String::new());
        let mut scopes: BTreeMap<String, Option<Scope>> = BTreeMap::new();
        loop {
            let rows: Vec<SealedRow> = store
                .query_consistent(
                    "SELECT scope_id, source_id, label, nonce, sealed, key_id, credential_id
                     FROM source_credentials
                     WHERE key_id = ?1 AND (scope_id, source_id, label) > (?2, ?3, ?4)
                     ORDER BY scope_id, source_id, label LIMIT ?5",
                    vec![
                        Value::from(previous.id()),
                        Value::from(after.0.as_str()),
                        Value::from(after.1.as_str()),
                        Value::from(after.2.as_str()),
                        Value::Integer(i64::from(batch)),
                    ],
                )
                .await?;
            let Some(last) = rows.last() else {
                return Ok(report);
            };
            after = (
                last.scope_id.clone(),
                last.source_id.clone(),
                last.label.clone(),
            );
            let mut txn = TxnBuilder::new();
            for row in rows {
                let (scope_id, source_id, label, credential_id) = (
                    row.scope_id.clone(),
                    row.source_id.clone(),
                    row.label.clone(),
                    row.credential_id.clone(),
                );
                if !scopes.contains_key(&scope_id) {
                    let found = ScopeRepo::by_id(store, &scope_id).await?;
                    scopes.insert(scope_id.clone(), found.map(|row| row.scope));
                }
                // None once the scope was erased, and its credentials with it.
                let Some(scope) = scopes.get(&scope_id).and_then(Option::as_ref) else {
                    continue;
                };
                let Ok((secret, read_nonce)) = row.open_for_reseal(previous) else {
                    report.tampered += 1;
                    continue;
                };
                let sealed = current.seal(
                    &Place {
                        scope_id: &scope_id,
                        source_id: &source_id,
                        label: &label,
                    },
                    &secret,
                )?;
                let decision = Decision::new(
                    DecisionId::new(format!("{KIND_RESEAL}-{}", uuid::Uuid::now_v7().simple())),
                    DecisionKind::new(KIND_RESEAL),
                    by.clone(),
                    Outcome::Allow,
                    "a source credential was sealed again under a new key",
                )
                .with_payload(serde_json::json!({
                    "scope": scope.to_string(),
                    "reason_code": ReasonCode::CredentialReseal.label(),
                    "source_id": source_id,
                    "credential_id": credential_id,
                    "key_id": current.id(),
                    "previous_key_id": previous.id(),
                }));
                let recorded = DecisionOutbox::stage_if(
                    scope,
                    &decision,
                    now,
                    "EXISTS (SELECT 1 FROM source_credentials
                             WHERE scope_id = ?1 AND credential_id = ?5 AND nonce = ?6)",
                    vec![
                        Value::from(credential_id),
                        Value::Blob(sealed.nonce.clone()),
                    ],
                )?;
                txn.push(Statement::with_params(
                    "UPDATE source_credentials SET nonce = ?1, sealed = ?2, key_id = ?3
                     WHERE scope_id = ?4 AND source_id = ?5 AND label = ?6
                     AND key_id = ?7 AND nonce = ?8",
                    vec![
                        Value::Blob(sealed.nonce),
                        Value::Blob(sealed.bytes),
                        Value::from(current.id()),
                        Value::from(scope_id),
                        Value::from(source_id),
                        Value::from(label),
                        Value::from(previous.id()),
                        Value::Blob(read_nonce),
                    ],
                ));
                // After the update, which leaves this nonce only where it held.
                txn.push(recorded);
            }
            if !txn.is_empty() {
                // Every second result is a Decision's.
                for result in store.txn(txn.into_statements()).await?.iter().step_by(2) {
                    report.resealed += result.rows_affected;
                }
            }
        }
    }
}

impl SealedRow {
    /// The one way to open a secret without a [`RunOpener`]. Only
    /// [`CredentialRepo::reseal`] may call it: it seals the secret again and
    /// returns none (065 D-18).
    fn open_for_reseal(
        self,
        previous: &SealingKey,
    ) -> Result<(SourceSecret, Vec<u8>), CredentialError> {
        self.unseal(previous)
    }

    /// Unseal this row, returning the nonce it was read with.
    fn unseal(self, key: &SealingKey) -> Result<(SourceSecret, Vec<u8>), CredentialError> {
        let nonce = self.nonce.clone();
        let secret = key.open(
            &Place {
                scope_id: &self.scope_id,
                source_id: &self.source_id,
                label: &self.label,
            },
            &self.key_id,
            Sealed {
                nonce: self.nonce,
                bytes: self.sealed,
            },
        )?;
        Ok((secret, nonce))
    }
}

/// Erase a scope's credentials with the rest of the scope (B-6, FR-005).
pub fn stage_scope_erasure(txn: &mut TxnBuilder, scope_id: &str) {
    txn.push(Statement::with_params(
        "DELETE FROM source_credentials WHERE scope_id = ?1",
        vec![Value::from(scope_id)],
    ));
}

#[cfg(test)]
mod tests {
    use super::SourceSecret;

    /// 065 B-5: the buffer itself zeroes on drop. This compiles only while the
    /// field's own type does so.
    #[test]
    fn b5_a_secrets_buffer_is_zeroed_on_drop() {
        fn zeroed_on_drop<T: zeroize::ZeroizeOnDrop>(_: &T) {}
        zeroed_on_drop(&SourceSecret(Default::default()).0);
    }
}
