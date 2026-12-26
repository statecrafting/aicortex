//! The reseal at boot after the deployment replaced its credential key (spec
//! 065 B-8), on a real in-process node.
//!
//! Every key here is one byte repeated, so none can be mistaken for a real one.
#![forbid(unsafe_code)]
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use aicortex::{Aicortex, credential_key};
use aicortex_api::credentials::KeyError;
use aicortex_store::{
    CredentialAccount, CredentialLabel, CredentialRepo, OpenerGrant, ReadStore, RunOpener, ScopeId,
    SealingKey, SourceSecret,
};
use aicortex_types::{Scope, SourceSystem};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use rahi_cli::{AppOutcome, Cell};
use rahi_edge::AppState;
use rahi_kernel::{Kernel, Manifest};
use rahi_ledger::{Ledger, LedgerSigner};
use rahi_store::{
    EncKey, EncKeys, Statement, Store, StoreConfig, StoreHandle, StoreSecrets, Value,
};
use rahi_types::{Config, Sub, UnixSeconds};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    net::{SocketAddr, TcpListener},
    time::Duration,
};

const BUDGET: Duration = Duration::from_secs(30);
const NOW: UnixSeconds = UnixSeconds::new(1_700_000_000);

fn free_addr() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("free loopback port");
    listener.local_addr().expect("bound address")
}

fn store_config(data_dir: std::path::PathBuf) -> StoreConfig {
    StoreConfig {
        node_id: 1,
        nodes: Vec::new(),
        data_dir,
        raft_addr: free_addr(),
        api_addr: free_addr(),
        secrets: StoreSecrets {
            secret_raft: "raft-secret-for-app-tests".to_owned(),
            secret_api: "api-secret-for-app-tests".to_owned(),
            enc_keys: EncKeys {
                active: "test".to_owned(),
                keys: vec![EncKey {
                    id: "test".to_owned(),
                    key: vec![23_u8; 32],
                }],
            },
        },
        backup_keep_days: 1,
        s3: None,
    }
}

struct Fixture {
    store: Store,
    _directory: tempfile::TempDir,
}

impl Fixture {
    async fn migrated() -> Self {
        let mut last = None;
        for _ in 0..5 {
            let directory = tempfile::tempdir().expect("temporary store directory");
            let config = store_config(directory.path().join("hiqlite"));
            let store = match Store::open(&config).await {
                Ok(store) => store,
                Err(error) if error.message().contains("Address already in use") => {
                    last = Some(error);
                    continue;
                }
                Err(error) => panic!("single-voter store: {error}"),
            };
            let migrated = async {
                store.handle().migrate(Aicortex::migrations()).await?;
                store
                    .handle()
                    .migrate_sets(&[], &Aicortex::migration_sets())
                    .await
            }
            .await;
            match migrated {
                Ok(_) => {
                    return Self {
                        store,
                        _directory: directory,
                    };
                }
                Err(error) if error.message().contains("request timed out") => {
                    let _ = store.shutdown().await;
                    last = Some(error);
                }
                Err(error) => panic!("the cell's migrations apply: {error}"),
            }
        }
        panic!("the fixture store is not ready: {last:?}")
    }

    fn handle(&self) -> StoreHandle {
        self.store.handle()
    }

    async fn shutdown(self) {
        self.store.shutdown().await.expect("the node stops");
    }
}

fn key(byte: u8) -> SealingKey {
    SealingKey::derive(&[byte; 32]).unwrap()
}

fn kek(byte: u8) -> String {
    STANDARD.encode([byte; 32])
}

/// What a deployment sets for the key and for the one it replaced.
fn deployment(current: Option<&str>, previous: Option<&str>) -> BTreeMap<String, String> {
    [
        ("AICORTEX_CREDENTIAL_KEK", current),
        ("AICORTEX_CREDENTIAL_KEK_PREVIOUS", previous),
    ]
    .into_iter()
    .filter_map(|(name, value)| Some((name.to_owned(), value?.to_owned())))
    .collect()
}

/// How many credentials each key seals.
async fn held(store: &StoreHandle) -> BTreeMap<String, u64> {
    let counts = CredentialRepo::counts_by_key(store, BUDGET).await.unwrap();
    counts.by_key
}

/// Both credentials under this one key.
fn one(byte: u8) -> BTreeMap<String, u64> {
    BTreeMap::from([(key(byte).id().to_owned(), 2)])
}

/// A run that `owner` started and that is going on, named after its owner.
async fn begin(store: &StoreHandle, scope: &Scope, source: &SourceSystem, owner: &str) {
    let begun = Statement::with_params(
        "INSERT INTO ingest_run
             (run_id, scope_id, source_id, started_by, state, item_budget, rate_per_second,
              started, touched)
         VALUES (?1, ?2, ?3, ?1, 'running', 1, 1, 1, 1)",
        vec![
            Value::from(owner),
            Value::from(&ScopeId::of(scope)),
            Value::from(source.as_str()),
        ],
    );
    store.txn(vec![begun]).await.unwrap();
}

#[derive(Deserialize)]
struct Queued {
    decision: String,
}

/// B-3: the routes read the key through the kernel. When the manifest does not
/// grant it, a key that is set is refused, and it is not taken for absent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b3_a_key_that_is_not_granted_is_refused() {
    let fixture = Fixture::migrated().await;
    let store = fixture.handle();
    let granted = "capabilities = [\"credential-kek\", \"credential-kek-previous\"]";
    let less = "capabilities = [\"credential-kek-previous\"]";
    assert!(Aicortex::MANIFEST.contains(granted));
    let manifest = Manifest::parse(&Aicortex::MANIFEST.replace(granted, less)).unwrap();
    let hash = manifest.hash().expect("manifest hashes");
    let ledger = Ledger::open(store.clone(), LedgerSigner::from_seed([9; 32]), hash)
        .await
        .expect("ledger opens");
    let kernel = Kernel::boot(manifest, store.clone(), ledger.clone())
        .await
        .expect("kernel boots");
    let origin = BTreeMap::from([("RAHI_PUBLIC_URL", "http://localhost:8080")]);
    let config = Config::from_env(&origin).expect("config parses");
    let state = AppState::new(kernel, store.clone(), ledger.clone(), config);

    let set = deployment(Some(&kek(2)), None);
    let refused = credential_key::reader(set)(state.clone()).await;
    let refused = refused.unwrap_err();
    assert!(matches!(refused, KeyError::Failed(_)), "{refused:?}");
    assert!(!format!("{refused:?}").contains(&kek(2)));
    drop(state);
    drop(ledger);
    fixture.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b8_a_boot_with_both_keys_reseals_and_any_other_boot_changes_nothing() {
    let fixture = Fixture::migrated().await;
    let store = fixture.handle();
    let manifest = Manifest::parse(Aicortex::MANIFEST).expect("manifest parses");
    let ledger = Ledger::open(
        store.clone(),
        LedgerSigner::from_seed([9; 32]),
        manifest.hash().expect("manifest hashes"),
    )
    .await
    .expect("ledger opens");
    let kernel = Kernel::boot(manifest.clone(), store.clone(), ledger.clone())
        .await
        .expect("kernel boots");
    let config = Config::from_env(&BTreeMap::from([(
        "RAHI_PUBLIC_URL",
        "http://localhost:8080",
    )]))
    .expect("config parses");
    let state = AppState::new(kernel, store.clone(), ledger.clone(), config);

    let mail = SourceSystem::new("mail").unwrap();
    let label = CredentialLabel::new("home").unwrap();
    for owner in ["alice", "bob"] {
        let secret = SourceSecret::new(owner.as_bytes().to_vec()).unwrap();
        let scope = Scope::personal(Sub::new(owner));
        let account = CredentialAccount {
            scope: &scope,
            source: &mail,
            label: &label,
        };
        CredentialRepo::put(&store, &account, &secret, &key(1), &scope.owner, NOW)
            .await
            .unwrap();
    }

    let (old, new) = (kek(1), kek(2));
    for (current, previous) in [
        (None, None),
        (Some(new.as_str()), None),
        (None, Some(old.as_str())),
        (Some("not a key"), Some(old.as_str())),
        (Some(new.as_str()), Some("not a key")),
    ] {
        let secrets = credential_key::secrets(deployment(current, previous));
        let report = credential_key::reseal_once(&state, &secrets, NOW).await;
        assert_eq!(report.unwrap().resealed, 0);
    }
    assert_eq!(held(&store).await, one(1));

    // The routes read the same key, and keep its three states apart.
    let read =
        |current: Option<&str>| credential_key::reader(deployment(current, None))(state.clone());
    assert_eq!(read(Some(&new)).await.unwrap().id(), key(2).id());
    let malformed = read(Some("not a key")).await.unwrap_err();
    assert!(matches!(malformed, KeyError::Malformed));
    assert!(matches!(read(None).await.unwrap_err(), KeyError::Absent));

    // The service reseals, then stays up until it is told to stop.
    let env = deployment(Some(&new), Some(&old));
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let worker = tokio::spawn(credential_key::work(
        state.clone(),
        credential_key::secrets(env.clone()),
        move || {
            let mut stopped = stopped.clone();
            async move {
                let _ = stopped.wait_for(|stop| *stop).await;
            }
        },
    ));
    for _ in 0..100 {
        if held(&store).await == one(2) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let verdict = credential_key::verdict(&env, &manifest, &store, BUDGET).await;
    assert_eq!(verdict.outcome, AppOutcome::Pass, "{verdict:?}");
    assert!(verdict.detail.contains("0 of 2"), "{verdict:?}");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!worker.is_finished(), "a service runs until it is stopped");
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(1), worker)
        .await
        .expect("the stop is prompt")
        .expect("the worker does not panic")
        .expect("the worker stops");

    let grant = OpenerGrant::take().unwrap();
    for owner in ["alice", "bob"] {
        let scope = Scope::personal(Sub::new(owner));
        begin(&store, &scope, &mail, owner).await;
        let opener = RunOpener::for_run(&grant, &store, owner).await.unwrap();
        let opened = CredentialRepo::open(&store, &opener, &label, &key(2)).await;
        assert_eq!(opened.unwrap().unwrap().expose(), owner.as_bytes());
    }
    let queued: Vec<Queued> =
        ReadStore::query_consistent(&store, "SELECT decision FROM decision_outbox", vec![])
            .await
            .unwrap();
    let resealed = queued
        .iter()
        .filter(|row| row.decision.contains("credential_reseal"));
    assert_eq!(resealed.count(), 2, "one Decision for each credential");

    drop(state);
    drop(ledger);
    fixture.shutdown().await;
}
