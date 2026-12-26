//! Source credentials at the store (spec 065 FR-001 to FR-005, FR-008).
//!
//! Every test injects its own key, which is FR-001: nothing here needs the
//! kernel or a real secret.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use aicortex_store::credential_repo::{MAX_LABEL_BYTES, MAX_RESEAL_BATCH, MAX_SECRET_BYTES};
use aicortex_store::{
    Authority, CredentialAccount, CredentialError, CredentialLabel, CredentialRepo, Eraser,
    Lifecycle, OpenerGrant, RunOpener, ScopeId, ScopeRepo, SealingKey, SourceSecret,
    WrittenCredential,
};
use aicortex_types::{Scope, SourceSystem};
use base64::Engine as _;
use rahi_store::{Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::{Sub, UnixSeconds};
use serde::Deserialize;

const PLAINTEXT: &str = "abcd-efgh-ijkl-mnop-app-password";
const NOW: UnixSeconds = UnixSeconds::new(1_700_000_000);

fn key(byte: u8) -> SealingKey {
    SealingKey::derive(&[byte; 32]).unwrap()
}

fn operator() -> Sub {
    Sub::new("aicortex-credentials")
}

fn mail() -> SourceSystem {
    SourceSystem::new("mail").unwrap()
}

fn label(text: &str) -> CredentialLabel {
    CredentialLabel::new(text).unwrap()
}

fn secret(text: &str) -> SourceSecret {
    SourceSecret::new(text.as_bytes().to_vec()).unwrap()
}

/// The owner of `scope`, who supplies and removes its credentials.
fn owner(scope: &Scope) -> Sub {
    scope.owner.clone()
}

async fn put(
    store: &StoreHandle,
    scope: &Scope,
    name: &str,
    text: &str,
    key: &SealingKey,
) -> WrittenCredential {
    put_at(store, scope, name, text, key, NOW).await
}

async fn put_at(
    store: &StoreHandle,
    scope: &Scope,
    name: &str,
    text: &str,
    key: &SealingKey,
    now: UnixSeconds,
) -> WrittenCredential {
    let account = CredentialAccount {
        scope,
        source: &mail(),
        label: &label(name),
    };
    CredentialRepo::put(store, &account, &secret(text), key, &owner(scope), now)
        .await
        .unwrap()
}

async fn open(
    store: &StoreHandle,
    scope: &Scope,
    name: &str,
    key: &SealingKey,
) -> Result<Option<Vec<u8>>, CredentialError> {
    open_from(store, scope, &mail(), name, key)
        .await
        .map(|found| found.map(|secret| secret.expose().to_vec()))
}

/// The one grant of this process, which these tests share.
fn grant() -> &'static OpenerGrant {
    static GRANT: OnceLock<OpenerGrant> = OnceLock::new();
    GRANT.get_or_init(|| OpenerGrant::take().unwrap())
}

#[test]
fn b5_the_grant_is_given_out_once() {
    let _held = grant();
    assert!(OpenerGrant::take().is_none());
}

/// A run that `by` started and that is still going on.
async fn begin(store: &StoreHandle, scope: &Scope, source: &SourceSystem, by: &str) -> String {
    let run_id = uuid::Uuid::now_v7().to_string();
    let mut txn = TxnBuilder::new();
    ScopeRepo::ensure(&mut txn, scope, NOW);
    txn.push(Statement::with_params(
        "INSERT INTO ingest_run
             (run_id, scope_id, source_id, started_by, state, item_budget, rate_per_second,
              started, touched)
         VALUES (?1, ?2, ?3, ?4, 'running', 1, 1, 1, 1)",
        vec![
            Value::from(run_id.as_str()),
            Value::from(&ScopeId::of(scope)),
            Value::from(source.as_str()),
            Value::from(by),
        ],
    ));
    store.txn(txn.into_statements()).await.unwrap();
    run_id
}

async fn end_runs(store: &StoreHandle) {
    run(
        store,
        "UPDATE ingest_run SET state = 'completed', finished = 2 WHERE state = 'running'",
    )
    .await;
}

/// Open a credential in a run of its own, as the runner would.
async fn open_from(
    store: &StoreHandle,
    scope: &Scope,
    source: &SourceSystem,
    name: &str,
    key: &SealingKey,
) -> Result<Option<SourceSecret>, CredentialError> {
    let run_id = begin(store, scope, source, scope.owner.as_str()).await;
    let opener = RunOpener::for_run(grant(), store, &run_id).await?;
    let opened = CredentialRepo::open(store, &opener, &label(name), key).await;
    end_runs(store).await;
    opened
}

async fn run(store: &StoreHandle, sql: &str) {
    store
        .txn(vec![Statement::new(sql.to_owned())])
        .await
        .unwrap();
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
struct Stored {
    label: String,
    credential_id: String,
    nonce: Vec<u8>,
    key_id: String,
}

async fn stored(store: &StoreHandle) -> Vec<Stored> {
    store
        .query_consistent(
            "SELECT scope_id, label, credential_id, nonce, key_id FROM source_credentials
             ORDER BY scope_id, source_id, label",
            vec![],
        )
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr002_a_round_trip_opens_and_a_moved_or_altered_value_does_not() {
    let fixture = common::Fixture::migrated().await;
    let store = fixture.handle();
    let (alice, bob) = (common::scope("alice"), common::scope("bob"));
    let current = key(1);
    // Bob's row makes his scope exist, so a value can be moved into it.
    put(&store, &bob, "own", "bob-secret", &current).await;

    put(&store, &alice, "work", PLAINTEXT, &current).await;
    assert_eq!(
        open(&store, &alice, "work", &current).await.unwrap(),
        Some(PLAINTEXT.as_bytes().to_vec())
    );
    assert_eq!(open(&store, &alice, "none", &current).await.unwrap(), None);
    assert_eq!(open(&store, &bob, "work", &current).await.unwrap(), None);

    let refused = open(&store, &alice, "work", &key(2)).await.unwrap_err();
    assert_eq!(refused, CredentialError::KeyMismatch);
    assert_eq!(refused.to_string(), "credential_key_mismatch");

    // Another label, then back, then another scope.
    run(
        &store,
        "UPDATE source_credentials SET label = 'moved' WHERE label = 'work'",
    )
    .await;
    let refused = open(&store, &alice, "moved", &current).await.unwrap_err();
    assert_eq!(refused, CredentialError::Tampered);
    assert_eq!(refused.to_string(), "credential_tampered");
    run(
        &store,
        "UPDATE source_credentials SET label = 'work' WHERE label = 'moved'",
    )
    .await;
    assert!(
        open(&store, &alice, "work", &current)
            .await
            .unwrap()
            .is_some()
    );
    run(
        &store,
        &format!(
            "UPDATE source_credentials SET scope_id = '{}' WHERE label = 'work'",
            ScopeId::of(&bob)
        ),
    )
    .await;
    assert_eq!(
        open(&store, &bob, "work", &current).await.unwrap_err(),
        CredentialError::Tampered
    );

    // Another source, another key id, and altered bytes.
    put(&store, &alice, "work", PLAINTEXT, &current).await;
    run(
        &store,
        "UPDATE source_credentials SET source_id = 'chat' WHERE source_id = 'mail'",
    )
    .await;
    let chat = SourceSystem::new("chat").unwrap();
    assert_eq!(
        open_from(&store, &alice, &chat, "work", &current)
            .await
            .unwrap_err(),
        CredentialError::Tampered
    );
    for change in [
        format!("key_id = '{}'", key(2).id()),
        "sealed = zeroblob(length(sealed))".to_owned(),
        "sealed = x''".to_owned(),
        "nonce = zeroblob(12)".to_owned(),
        "nonce = x'00'".to_owned(),
    ] {
        put(&store, &alice, "altered", PLAINTEXT, &current).await;
        run(
            &store,
            &format!("UPDATE source_credentials SET {change} WHERE label = 'altered'"),
        )
        .await;
        let with = if change.starts_with("key_id") {
            key(2)
        } else {
            key(1)
        };
        assert_eq!(
            open(&store, &alice, "altered", &with).await.unwrap_err(),
            CredentialError::Tampered,
            "{change}"
        );
    }
    fixture.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b1_b8_a_replacement_keeps_the_row_and_a_deletion_removes_it() {
    let fixture = common::Fixture::migrated().await;
    let store = fixture.handle();
    let alice = common::scope("alice");
    let current = key(1);
    put(&store, &alice, "home", "home-secret", &current).await;
    put(&store, &alice, "work", "first-secret", &current).await;
    let before = stored(&store).await;
    assert_eq!(before.len(), 2);
    assert_ne!(before[0].credential_id, before[1].credential_id);
    assert_ne!(before[0].nonce, before[1].nonce);

    let later = UnixSeconds::new(NOW.get() + 60);
    let written = put_at(&store, &alice, "work", "second-secret", &current, later).await;
    assert!(written.replaced);
    assert_eq!(written.id, before[1].credential_id);
    let after = stored(&store).await;
    assert_eq!(after.len(), 2, "one credential per source and label");
    assert_eq!(after[1].credential_id, before[1].credential_id);
    assert_ne!(after[1].nonce, before[1].nonce, "every seal draws a nonce");
    assert_eq!(
        open(&store, &alice, "work", &current).await.unwrap(),
        Some(b"second-secret".to_vec())
    );

    let listed = CredentialRepo::list(&store, &alice).await.unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!((listed[0].created, listed[0].rotated), (NOW, None));
    assert_eq!((listed[1].created, listed[1].rotated), (NOW, Some(later)));
    assert_eq!(listed[1].label.as_str(), "work");
    assert_eq!(listed[1].key_id, current.id());
    assert_eq!(listed[1].id, after[1].credential_id);
    assert!(
        CredentialRepo::list(&store, &common::scope("bob"))
            .await
            .unwrap()
            .is_empty()
    );

    let home = before[0].credential_id.as_str();
    let bob = common::scope("bob");
    for (scope, id, gone) in [
        (&bob, home, false),
        (&alice, "no such id", false),
        (&alice, home, true),
        (&alice, home, false),
    ] {
        let deleted = CredentialRepo::delete(&store, scope, id, &owner(scope), later).await;
        assert_eq!(deleted.unwrap(), gone);
    }
    let left = stored(&store).await;
    assert_eq!(left, after[1..].to_vec(), "only alice's own row went");
    fixture.shutdown().await;
}

/// B-7: a write, a replacement and a deletion each leave one Decision, which
/// names the credential by its id. What did not happen leaves none.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b7_each_write_replacement_and_deletion_is_one_decision() {
    let fixture = common::Fixture::migrated().await;
    let store = fixture.handle();
    let alice = common::scope("alice");
    let (old, current) = (key(1), key(2));
    let name = "home@example.org";
    let id = put(&store, &alice, name, PLAINTEXT, &old).await.id;
    put(&store, &alice, name, PLAINTEXT, &current).await;
    let by = owner(&alice);
    assert!(
        !CredentialRepo::delete(&store, &alice, "none", &by, NOW)
            .await
            .unwrap()
    );
    assert!(
        CredentialRepo::delete(&store, &alice, &id, &by, NOW)
            .await
            .unwrap()
    );
    assert!(
        !CredentialRepo::delete(&store, &alice, &id, &by, NOW)
            .await
            .unwrap()
    );

    let queued: Vec<Queued> = store
        .query_consistent(
            "SELECT decision FROM decision_outbox ORDER BY rowid",
            vec![],
        )
        .await
        .unwrap();
    let mut seen = Vec::new();
    for row in &queued {
        assert!(!row.decision.contains("example.org") && !row.decision.contains(PLAINTEXT));
        let decision: serde_json::Value = serde_json::from_str(&row.decision).unwrap();
        assert_eq!(decision["actor"], alice.owner.as_str());
        seen.push(decision["payload"].clone());
    }
    let expected = |reason: &str, key: &SealingKey| {
        serde_json::json!({
            "scope": alice.to_string(),
            "reason_code": reason,
            "source_id": "mail",
            "credential_id": id,
            "key_id": key.id(),
        })
    };
    assert_eq!(
        seen,
        [
            expected("credential_write", &old),
            expected("credential_replace", &current),
            expected("credential_delete", &current),
        ]
    );
    fixture.shutdown().await;
}

/// B-7: the Decision and the change are one transaction.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b7_a_change_that_cannot_be_recorded_does_not_happen() {
    let fixture = common::Fixture::migrated().await;
    let store = fixture.handle();
    let alice = common::scope("alice");
    let current = key(1);
    let id = put(&store, &alice, "work", PLAINTEXT, &current).await.id;
    let before = stored(&store).await;
    run(
        &store,
        "CREATE TRIGGER no_record BEFORE INSERT ON decision_outbox
         BEGIN SELECT RAISE(ABORT, 'injected outbox failure'); END",
    )
    .await;
    for name in ["work", "new"] {
        let account = CredentialAccount {
            scope: &alice,
            source: &mail(),
            label: &label(name),
        };
        let by = owner(&alice);
        CredentialRepo::put(&store, &account, &secret("other"), &current, &by, NOW)
            .await
            .unwrap_err();
    }
    CredentialRepo::delete(&store, &alice, &id, &owner(&alice), NOW)
        .await
        .unwrap_err();
    assert_eq!(stored(&store).await, before);
    fixture.shutdown().await;
}

/// Whether any file under `root` holds `needle`.
fn on_disk(root: &Path, needle: &[u8]) -> bool {
    std::fs::read_dir(root).unwrap().flatten().any(|entry| {
        let path = entry.path();
        if path.is_dir() {
            on_disk(&path, needle)
        } else {
            holds(&std::fs::read(&path).unwrap_or_default(), needle)
        }
    })
}

fn holds(bytes: &[u8], needle: &[u8]) -> bool {
    bytes.windows(needle.len()).any(|window| window == needle)
}

/// Every `table.column` whose values hold `needle`.
async fn columns_holding(node: &common::Node, needle: &[u8]) -> Vec<String> {
    #[derive(Deserialize)]
    struct Column {
        tbl: String,
        col: String,
    }
    let columns: Vec<Column> = node
        .handle()
        .query_consistent(
            "SELECT m.name AS tbl, c.name AS col FROM sqlite_master m
             JOIN pragma_table_info(m.name) c WHERE m.type = 'table'",
            vec![],
        )
        .await
        .unwrap();
    assert!(columns.iter().any(|column| column.tbl == "outbox"));
    let mut found = Vec::new();
    for Column { tbl, col } in columns {
        let sql = format!(
            "SELECT COUNT(*) AS count FROM \"{tbl}\" WHERE instr(CAST(\"{col}\" AS BLOB), ?1) > 0"
        );
        if common::count(node, &sql, vec![Value::Blob(needle.to_vec())]).await > 0 {
            found.push(format!("{tbl}.{col}"));
        }
    }
    found
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr003_no_table_log_or_backup_holds_the_plaintext() {
    const LABEL: &str = "a-label-to-find";
    let node = common::node().await;
    let alice = common::scope("alice");
    // A capture beside it, so the outbox and work tables are not empty.
    capture(&node, &alice).await;
    put(&node.handle(), &alice, LABEL, PLAINTEXT, &key(1)).await;
    put(&node.handle(), &alice, LABEL, PLAINTEXT, &key(1)).await;
    let backup = common::backup_bytes(&node).await;

    // The scan finds what is stored in the clear, so its silence means
    // something.
    assert_eq!(
        columns_holding(&node, LABEL.as_bytes()).await,
        ["source_credentials.label"]
    );
    assert!(on_disk(node.dir.path(), LABEL.as_bytes()));
    assert!(holds(&backup, LABEL.as_bytes()));

    let encoded = base64::engine::general_purpose::STANDARD_NO_PAD.encode(PLAINTEXT);
    let hex = aicortex_store::webhook_tables::hex(PLAINTEXT.as_bytes());
    for needle in [PLAINTEXT, encoded.as_str(), hex.as_str()] {
        assert_eq!(
            columns_holding(&node, needle.as_bytes()).await,
            Vec::<String>::new()
        );
        assert!(!on_disk(node.dir.path(), needle.as_bytes()), "{needle}");
        assert!(!holds(&backup, needle.as_bytes()), "{needle}");
    }
    node.shutdown().await;
}

/// B-3: a deployment sets the key as 32 bytes in base64, and nothing else is
/// accepted as one.
#[test]
fn b3_a_key_is_read_from_base64() {
    let encode = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
    let read = SealingKey::from_base64(&encode(&[1; 32])).unwrap();
    assert_eq!(read.id(), key(1).id());
    for bad in [
        String::new(),
        "!".repeat(44),
        encode(&[1; 31]),
        encode(&[1; 33]),
        encode(&[1; 32]) + "\n",
    ] {
        let refused = SealingKey::from_base64(&bad).unwrap_err().to_string();
        assert!(bad.is_empty() || !refused.contains(&bad), "{refused}");
    }
}

#[test]
fn fr004_a_secret_prints_a_redaction_and_is_not_serialize() {
    let held = secret(PLAINTEXT);
    assert_eq!(format!("{held:?}"), "[redacted source secret]");
    assert_eq!(format!("{held}"), "[redacted source secret]");
    assert_eq!(format!("{held:#?}"), "[redacted source secret]");

    // Two blanket impls apply to a `Serialize` type and one to any other, so
    // this names a single function only while `SourceSecret` is not one.
    trait Ambiguous<Marker> {
        fn check() {}
    }
    struct Serializable;
    impl<T> Ambiguous<()> for T {}
    impl<T: serde::Serialize> Ambiguous<Serializable> for T {}
    <SourceSecret as Ambiguous<_>>::check();
}

#[test]
fn b2_b3_inputs_are_bounded_and_no_refusal_quotes_them() {
    assert!(SourceSecret::new(Vec::new()).is_err());
    assert!(SourceSecret::new(vec![b'x'; MAX_SECRET_BYTES]).is_ok());
    let long = PLAINTEXT.repeat(MAX_SECRET_BYTES);
    let refused = SourceSecret::new(long.into_bytes()).unwrap_err();
    assert!(!refused.to_string().contains(PLAINTEXT));

    for bad in ["", " work", "work ", "wo\nrk"] {
        assert!(CredentialLabel::new(bad).is_err(), "{bad:?}");
    }
    assert!(CredentialLabel::new("x".repeat(MAX_LABEL_BYTES)).is_ok());
    assert!(CredentialLabel::new("x".repeat(MAX_LABEL_BYTES + 1)).is_err());

    for length in [0, 31, 33] {
        assert!(SealingKey::derive(&vec![1; length]).is_err());
    }
    // SHA-256 of 32 zero bytes begins 66687aadf862bd77.
    assert_eq!(key(0).id(), "66687aadf862bd77");
    assert_eq!(
        format!("{:?}", key(0)),
        "SealingKey { id: \"66687aadf862bd77\", .. }"
    );
}

async fn capture(node: &common::Node, scope: &Scope) {
    let memory = common::memory(scope, "a memory beside a credential", NOW.get());
    let mut txn = TxnBuilder::new();
    Lifecycle::new()
        .capture(
            &node.handle(),
            &mut txn,
            &common::admit(&memory),
            &common::work(&memory),
        )
        .await
        .unwrap();
    node.handle().txn(txn.into_statements()).await.unwrap();
}

async fn erase(node: &common::Node, scope: &Scope) -> Result<(), rahi_types::Error> {
    Eraser::new()
        .erase_scope(
            &node.handle(),
            &node.ledger,
            scope,
            &Authority::of(scope.owner.clone()),
            100,
            NOW,
        )
        .await
        .map(|_| ())
}

/// B-5: the right to open comes from a run that is going on and that the
/// scope's owner started. It reaches that run's source only and ends with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b5_a_secret_opens_only_for_a_run_its_owner_started() {
    let fixture = common::Fixture::migrated().await;
    let store = fixture.handle();
    let (alice, key) = (common::scope("alice"), key(1));
    put(&store, &alice, "work", PLAINTEXT, &key).await;

    let refused = RunOpener::for_run(grant(), &store, "no such run")
        .await
        .unwrap_err();
    assert_eq!(refused.code(), "credential_no_run");
    let by_bob = begin(&store, &alice, &mail(), "bob").await;
    let refused = RunOpener::for_run(grant(), &store, &by_bob)
        .await
        .unwrap_err();
    assert_eq!(refused, CredentialError::NoRun);
    end_runs(&store).await;

    let run_id = begin(&store, &alice, &mail(), alice.owner.as_str()).await;
    let opener = RunOpener::for_run(grant(), &store, &run_id).await.unwrap();
    let opened = CredentialRepo::open(&store, &opener, &label("work"), &key).await;
    assert_eq!(opened.unwrap().unwrap().expose(), PLAINTEXT.as_bytes());

    let chat = SourceSystem::new("chat").unwrap();
    let other = begin(&store, &alice, &chat, alice.owner.as_str()).await;
    let other = RunOpener::for_run(grant(), &store, &other).await.unwrap();
    let elsewhere = CredentialRepo::open(&store, &other, &label("work"), &key).await;
    assert!(elsewhere.unwrap().is_none(), "another source's run");

    end_runs(&store).await;
    let late = CredentialRepo::open(&store, &opener, &label("work"), &key).await;
    assert_eq!(late.unwrap_err(), CredentialError::NoRun);
    fixture.shutdown().await;
}

/// B-5, a second guard behind the types: no crate but the runner's asks for
/// an opener or reads a secret, and only the cell's composition takes the grant.
/// In the runner's crate only the runner asks for one, so no adapter opens a
/// secret past it (D-16).
#[test]
fn b5_only_ingest_opens_a_secret() {
    fn sources(folder: &Path, found: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                sources(&path, found);
            } else if path.extension().is_some_and(|kind| kind == "rs") {
                found.push(path);
            }
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut read = 0;
    for folder in ["crates", "apps"] {
        for entry in std::fs::read_dir(root.join(folder)).unwrap() {
            let member = entry.unwrap().path();
            if !member.join("src").is_dir() {
                continue;
            }
            let ingest = member.ends_with("aicortex-ingest");
            let mut found = Vec::new();
            sources(&member.join("src"), &mut found);
            for path in found {
                read += 1;
                let text = std::fs::read_to_string(&path).unwrap();
                let mut code = text
                    .lines()
                    .filter(|line| !line.trim_start().starts_with("//"));
                let runner = ingest && path.ends_with("src/run.rs");
                assert!(
                    !code.any(|line| (line.contains("RunOpener::for_run") && !runner)
                        || (line.contains(".run_opener(") && !ingest)
                        || (line.contains("OpenerGrant::take") && !path.ends_with("cell.rs"))
                        || (line.contains(".expose()") && !ingest)),
                    "{} opens a source secret",
                    path.display()
                );
            }
        }
    }
    assert!(read > 50, "the scan read {read} files");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr005_scope_erasure_removes_credentials_in_the_same_transaction() {
    const LIVE: &str = "SELECT COUNT(*) AS count FROM memory WHERE status <> 'erased'";
    let node = common::node().await;
    let store = node.handle();
    let (alice, bob) = (common::scope("alice"), common::scope("bob"));
    capture(&node, &alice).await;
    put(&store, &alice, "work", PLAINTEXT, &key(1)).await;
    put(&store, &alice, "home", PLAINTEXT, &key(1)).await;
    put(&store, &bob, "work", PLAINTEXT, &key(1)).await;

    // When the credentials cannot go, the memory does not go either.
    run(
        &store,
        "CREATE TRIGGER keep_credentials BEFORE DELETE ON source_credentials
         BEGIN SELECT RAISE(ABORT, 'injected credential failure'); END",
    )
    .await;
    assert!(erase(&node, &alice).await.is_err());
    assert_eq!(common::count(&node, LIVE, vec![]).await, 1);
    assert_eq!(stored(&store).await.len(), 3);
    run(&store, "DROP TRIGGER keep_credentials").await;

    // And when a memory cannot go, the credentials stay.
    run(
        &store,
        "CREATE TRIGGER keep_memory BEFORE UPDATE OF status ON memory
         BEGIN SELECT RAISE(ABORT, 'injected memory failure'); END",
    )
    .await;
    assert!(erase(&node, &alice).await.is_err());
    assert_eq!(stored(&store).await.len(), 3);
    run(&store, "DROP TRIGGER keep_memory").await;

    erase(&node, &alice).await.unwrap();
    assert_eq!(common::count(&node, LIVE, vec![]).await, 0);
    assert_eq!(CredentialRepo::list(&store, &alice).await.unwrap(), []);
    assert_eq!(CredentialRepo::list(&store, &bob).await.unwrap().len(), 1);

    // A credential is all the scope holds now: a repeated erasure must not
    // replay the finished one and leave it.
    put(&store, &alice, "again", PLAINTEXT, &key(1)).await;
    erase(&node, &alice).await.unwrap();
    assert_eq!(CredentialRepo::list(&store, &alice).await.unwrap(), []);
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr008_an_interrupted_reseal_resumes_and_the_new_key_opens_every_row() {
    let mut node = common::node().await;
    let alice = common::scope("alice");
    let (previous, current) = (key(1), key(2));
    for name in ["a", "b", "c", "d", "e"] {
        put(&node.handle(), &alice, name, name, &previous).await;
    }
    let original = stored(&node.handle()).await;

    // The second batch of two fails, as if the cell had stopped there.
    run(
        &node.handle(),
        "CREATE TRIGGER stop_reseal BEFORE UPDATE ON source_credentials
         WHEN OLD.label = 'd' BEGIN SELECT RAISE(ABORT, 'injected stop'); END",
    )
    .await;
    assert!(
        CredentialRepo::reseal(&node.handle(), &current, &previous, 2, &operator(), NOW)
            .await
            .is_err()
    );
    node = node.reopen().await;
    let partial = stored(&node.handle()).await;
    let moved = |rows: &[Stored]| -> Vec<bool> {
        rows.iter().map(|row| row.key_id == current.id()).collect()
    };
    assert_eq!(moved(&partial), [true, true, false, false, false]);
    let counts = CredentialRepo::counts_by_key(&node.handle(), Duration::from_secs(30))
        .await
        .unwrap();
    assert!(counts.complete);
    assert_eq!(
        counts.by_key,
        BTreeMap::from([(previous.id().to_owned(), 3), (current.id().to_owned(), 2)]),
        "AC-3 counts what is left"
    );
    let cut = CredentialRepo::counts_by_key(&node.handle(), Duration::ZERO).await;
    assert!(!cut.unwrap().complete);
    assert_eq!(
        partial[2..],
        original[2..],
        "a failed batch changes nothing"
    );
    run(&node.handle(), "DROP TRIGGER stop_reseal").await;

    let report = CredentialRepo::reseal(&node.handle(), &current, &previous, 2, &operator(), NOW)
        .await
        .unwrap();
    assert_eq!((report.resealed, report.tampered), (3, 0));
    let finished = stored(&node.handle()).await;
    assert_eq!(moved(&finished), [true; 5]);
    assert_eq!(finished[..2], partial[..2], "a resealed row is not redone");

    // A second boot, without the previous key.
    node = node.reopen().await;
    for (row, name) in ["a", "b", "c", "d", "e"].into_iter().enumerate() {
        assert_eq!(
            open(&node.handle(), &alice, name, &current).await.unwrap(),
            Some(name.as_bytes().to_vec())
        );
        assert_eq!(finished[row].credential_id, original[row].credential_id);
    }
    let listed = CredentialRepo::list(&node.handle(), &alice).await.unwrap();
    assert!(listed.iter().all(|row| row.rotated.is_none()));
    let again = CredentialRepo::reseal(&node.handle(), &current, &previous, 2, &operator(), NOW)
        .await
        .unwrap();
    assert_eq!((again.resealed, again.tampered), (0, 0));
    node.shutdown().await;
}

#[derive(Debug, Deserialize)]
struct Queued {
    decision: String,
}

/// B-7: a reseal leaves one Decision per credential, which names the scope,
/// source, credential and key ids and nothing else about it. One that changed
/// nothing leaves none.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b7_each_reseal_is_a_decision_that_names_no_label() {
    let fixture = common::Fixture::migrated().await;
    let store = fixture.handle();
    let alice = common::scope("alice");
    let (previous, current) = (key(1), key(2));
    for name in ["home@example.org", "replaced meanwhile"] {
        put(&store, &alice, name, PLAINTEXT, &previous).await;
    }
    run(
        &store,
        "CREATE TRIGGER lose_the_race BEFORE UPDATE ON source_credentials
         WHEN OLD.label = 'replaced meanwhile' BEGIN SELECT RAISE(IGNORE); END",
    )
    .await;

    let report = CredentialRepo::reseal(&store, &current, &previous, 10, &operator(), NOW)
        .await
        .unwrap();
    assert_eq!((report.resealed, report.tampered), (1, 0));
    let queued: Vec<Queued> = store
        .query_consistent(
            "SELECT decision FROM decision_outbox WHERE decision LIKE '%credential_reseal%'",
            vec![],
        )
        .await
        .unwrap();
    assert_eq!(queued.len(), 1, "{queued:?}");
    let text = &queued[0].decision;
    assert!(!text.contains("example.org") && !text.contains(PLAINTEXT));
    let decision: serde_json::Value = serde_json::from_str(text).unwrap();
    assert_eq!(decision["actor"], "aicortex-credentials");
    let resealed = CredentialRepo::list(&store, &alice).await.unwrap();
    let resealed = resealed
        .iter()
        .find(|row| row.key_id == current.id())
        .unwrap();
    assert_eq!(
        decision["payload"],
        serde_json::json!({
            "scope": alice.to_string(),
            "reason_code": "credential_reseal",
            "source_id": "mail",
            "credential_id": resealed.id,
            "key_id": current.id(),
            "previous_key_id": previous.id(),
        })
    );
    fixture.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b8_a_reseal_steps_over_a_tampered_row_and_a_full_batch_commits() {
    let fixture = common::Fixture::migrated().await;
    let store = fixture.handle();
    let (previous, current) = (key(1), key(2));
    let (alice, bob) = (common::scope("alice"), common::scope("bob"));
    let longest = "s".repeat(MAX_SECRET_BYTES);
    for index in 0..MAX_RESEAL_BATCH {
        let name = format!("{index:0>width$}", width = MAX_LABEL_BYTES);
        put(&store, &alice, &name, &longest, &previous).await;
    }
    put(&store, &bob, "bad", PLAINTEXT, &previous).await;
    put(&store, &bob, "worse", PLAINTEXT, &previous).await;
    run(
        &store,
        "UPDATE source_credentials SET sealed = x'00' WHERE label = 'bad'",
    )
    .await;

    for batch in [0, MAX_RESEAL_BATCH + 1] {
        assert!(
            CredentialRepo::reseal(&store, &current, &previous, batch, &operator(), NOW)
                .await
                .is_err()
        );
    }
    let same = CredentialRepo::reseal(&store, &previous, &previous, 10, &operator(), NOW)
        .await
        .unwrap();
    assert_eq!((same.resealed, same.tampered), (0, 0));

    let report = CredentialRepo::reseal(
        &store,
        &current,
        &previous,
        MAX_RESEAL_BATCH,
        &operator(),
        NOW,
    )
    .await
    .unwrap();
    assert_eq!(
        (report.resealed, report.tampered),
        (u64::from(MAX_RESEAL_BATCH) + 1, 1)
    );
    assert_eq!(
        open(&store, &bob, "bad", &current).await.unwrap_err(),
        CredentialError::KeyMismatch
    );
    assert!(
        open(&store, &bob, "worse", &current)
            .await
            .unwrap()
            .is_some()
    );
    fixture.shutdown().await;
}

/// B-2, B-3: how a value is sealed does not change unseen. This one was sealed
/// outside this program, by the words of the spec: the key id is the first 8
/// bytes of SHA-256 over the key, the data key is HKDF-SHA256 with the key id as
/// info, and the scope, source, label and key id are bound. One written today
/// has to open in every later version.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b2_a_value_sealed_elsewhere_by_the_same_rules_opens() {
    let fixture = common::Fixture::migrated().await;
    let store = fixture.handle();
    let alice = common::scope("alice");
    put(&store, &alice, "work", PLAINTEXT, &key(1)).await;
    assert_eq!(key(1).id(), "72cd6e8422c407fb");
    run(
        &store,
        "UPDATE source_credentials SET nonce = x'070707070707070707070707',
         sealed = x'8a4fec0886c3fcf01b872bdd5458c557114bcbbac5735a10e02cfe257678'",
    )
    .await;
    assert_eq!(
        open(&store, &alice, "work", &key(1)).await.unwrap(),
        Some(b"not a password".to_vec())
    );
    fixture.shutdown().await;
}

/// B-1, D-8: a credential that is deleted and supplied again is another one, so
/// a ledger entry never points at it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b1_a_credential_supplied_again_after_a_deletion_has_a_new_id() {
    let fixture = common::Fixture::migrated().await;
    let store = fixture.handle();
    let alice = common::scope("alice");
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..3 {
        let written = put(&store, &alice, "work", PLAINTEXT, &key(1)).await;
        assert!(!written.replaced);
        assert_eq!(written.id.len(), 32, "16 bytes in hex");
        assert!(seen.insert(written.id.clone()));
        let gone = CredentialRepo::delete(&store, &alice, &written.id, &owner(&alice), NOW).await;
        assert!(gone.unwrap());
    }
    fixture.shutdown().await;
}

/// B-7, B-8: a reseal writes over nothing its owner supplied meanwhile, and it
/// does not happen when its Decision cannot be recorded.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b8_a_reseal_yields_to_a_replacement_and_needs_its_decision() {
    let node = common::node().await;
    let store = node.handle();
    let alice = common::scope("alice");
    let (previous, current) = (key(1), key(2));
    for name in ["a", "b"] {
        put(&store, &alice, name, name, &previous).await;
    }
    let before = stored(&store).await;
    run(
        &store,
        "CREATE TRIGGER no_record BEFORE INSERT ON decision_outbox
         BEGIN SELECT RAISE(ABORT, 'injected outbox failure'); END",
    )
    .await;
    let refused = CredentialRepo::reseal(&store, &current, &previous, 10, &operator(), NOW).await;
    refused.unwrap_err();
    assert_eq!(stored(&store).await, before);
    run(&store, "DROP TRIGGER no_record").await;

    // Between the read and the write, b gets another value under the same key.
    run(
        &store,
        "CREATE TRIGGER replaced AFTER UPDATE ON source_credentials WHEN OLD.label = 'a'
         BEGIN UPDATE source_credentials SET nonce = x'0101' WHERE label = 'b'; END",
    )
    .await;
    let report = CredentialRepo::reseal(&store, &current, &previous, 10, &operator(), NOW)
        .await
        .unwrap();
    assert_eq!((report.resealed, report.tampered), (1, 0));
    let after = stored(&store).await;
    assert_eq!(after[0].key_id, current.id());
    assert_eq!(after[1].key_id, previous.id());
    assert_eq!(after[1].nonce, [1, 1], "what came meanwhile is kept");
    let told = "SELECT COUNT(*) AS count FROM decision_outbox
                WHERE decision LIKE '%credential_reseal%'";
    assert_eq!(common::count(&node, told, vec![]).await, 1);
    node.shutdown().await;
}
