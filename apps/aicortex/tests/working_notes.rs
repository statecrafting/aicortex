//! The removal of expired working notes on a real in-process node (spec 035
//! B-5).
#![forbid(unsafe_code)]
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use aicortex::{Aicortex, working_notes_service};
use rahi_cli::Cell;
use rahi_store::{EncKey, EncKeys, Statement, Store, StoreConfig, StoreHandle, StoreSecrets};
use std::{
    net::{SocketAddr, TcpListener},
    time::Duration,
};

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

#[derive(serde::Deserialize)]
struct Left {
    note_id: String,
}

async fn left(store: &StoreHandle) -> Vec<String> {
    let rows: Vec<Left> = store
        .query_consistent(
            "SELECT note_id FROM working_memory ORDER BY note_id",
            vec![],
        )
        .await
        .unwrap();
    rows.into_iter().map(|row| row.note_id).collect()
}

/// B-5: the service removes what has expired, in batches until none is left,
/// keeps what lives, and stops while it waits.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b5_expired_notes_are_removed_without_anybody_asking() {
    let fixture = Fixture::migrated().await;
    let store = fixture.handle();
    // More than one pass removes, all long expired, and one that has not.
    let notes = "INSERT INTO working_memory (scope_id, note_id, document, posted, expires)
        WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 501)
        SELECT 's', 'old ' || i, '{}', 1, 2 FROM n
        UNION ALL SELECT 's', 'live', '{}', 1, 4000000000";
    store
        .txn(vec![Statement::with_params(notes, vec![])])
        .await
        .unwrap();
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let worker = tokio::spawn(working_notes_service::work(store.clone(), move || {
        let mut stopped = stopped.clone();
        async move {
            let _ = stopped.wait_for(|stop| *stop).await;
        }
    }));
    let removed = async {
        while left(&store).await != ["live"] {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(30), removed)
        .await
        .expect("the expired notes go");
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(5), worker)
        .await
        .expect("the wait is interrupted")
        .expect("the service does not panic")
        .expect("the service stops");
    drop(store);
    fixture.shutdown().await;
}
