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

use std::path::Path;

use aicortex_store::credential_repo::{MAX_LABEL_BYTES, MAX_RESEAL_BATCH, MAX_SECRET_BYTES};
use aicortex_store::{
    Authority, CredentialError, CredentialLabel, CredentialRepo, Eraser, Lifecycle, ScopeId,
    SealingKey, SourceSecret,
};
use aicortex_types::{Scope, SourceSystem};
use base64::Engine as _;
use rahi_store::{Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::UnixSeconds;
use serde::Deserialize;

const PLAINTEXT: &str = "abcd-efgh-ijkl-mnop-app-password";
const NOW: UnixSeconds = UnixSeconds::new(1_700_000_000);

fn key(byte: u8) -> SealingKey {
    SealingKey::derive(&[byte; 32]).unwrap()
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

async fn put(store: &StoreHandle, scope: &Scope, name: &str, text: &str, key: &SealingKey) {
    let mut txn = TxnBuilder::new();
    CredentialRepo::stage_put(
        &mut txn,
        scope,
        &mail(),
        &label(name),
        &secret(text),
        key,
        NOW,
    )
    .unwrap();
    store.txn(txn.into_statements()).await.unwrap();
}

async fn open(
    store: &StoreHandle,
    scope: &Scope,
    name: &str,
    key: &SealingKey,
) -> Result<Option<Vec<u8>>, CredentialError> {
    CredentialRepo::open(store, scope, &mail(), &label(name), key)
        .await
        .map(|found| found.map(|secret| secret.expose().to_vec()))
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
        CredentialRepo::open(&store, &alice, &chat, &label("work"), &current)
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
    let mut txn = TxnBuilder::new();
    CredentialRepo::stage_put(
        &mut txn,
        &alice,
        &mail(),
        &label("work"),
        &secret("second-secret"),
        &current,
        later,
    )
    .unwrap();
    store.txn(txn.into_statements()).await.unwrap();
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

    let mut txn = TxnBuilder::new();
    CredentialRepo::stage_delete(&mut txn, &common::scope("bob"), &mail(), &label("work"));
    CredentialRepo::stage_delete(&mut txn, &alice, &mail(), &label("home"));
    store.txn(txn.into_statements()).await.unwrap();
    let left = stored(&store).await;
    assert_eq!(left, after[1..].to_vec(), "only alice's own row went");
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
        CredentialRepo::reseal(&node.handle(), &current, &previous, 2)
            .await
            .is_err()
    );
    node = node.reopen().await;
    let partial = stored(&node.handle()).await;
    let moved = |rows: &[Stored]| -> Vec<bool> {
        rows.iter().map(|row| row.key_id == current.id()).collect()
    };
    assert_eq!(moved(&partial), [true, true, false, false, false]);
    assert_eq!(
        partial[2..],
        original[2..],
        "a failed batch changes nothing"
    );
    run(&node.handle(), "DROP TRIGGER stop_reseal").await;

    let report = CredentialRepo::reseal(&node.handle(), &current, &previous, 2)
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
    let again = CredentialRepo::reseal(&node.handle(), &current, &previous, 2)
        .await
        .unwrap();
    assert_eq!((again.resealed, again.tampered), (0, 0));
    node.shutdown().await;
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
            CredentialRepo::reseal(&store, &current, &previous, batch)
                .await
                .is_err()
        );
    }
    let same = CredentialRepo::reseal(&store, &previous, &previous, 10)
        .await
        .unwrap();
    assert_eq!((same.resealed, same.tampered), (0, 0));

    let report = CredentialRepo::reseal(&store, &current, &previous, MAX_RESEAL_BATCH)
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
