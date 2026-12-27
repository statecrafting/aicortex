//! Promotion expiry across scopes on a real in-process node (spec 023 B-7).
#![forbid(unsafe_code)]
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use aicortex::{Aicortex, curation_service, promotion_expiry_service};
use aicortex_curate::{MIN_REVIEW_INTERVAL_SECS, Promoter, ReviewFilter, ReviewQueue};
use aicortex_store::curation_tables::{Worker, WorkerConfig};
use aicortex_store::{Counters, CurationRepo, Lifecycle, MemoryRepo, ScopeId};
use aicortex_types::{
    Actor, ActorId, Importance, Memory, MemoryBody, MemoryId, MemoryKind, MemoryParts,
    PromotionGrant, Provenance, Scope, SourceRef, SourceSystem, Status, TrustClass,
};
use rahi_cli::Cell;
use rahi_edge::AppState;
use rahi_kernel::{Kernel, Manifest};
use rahi_ledger::{Ledger, LedgerSigner};
use rahi_store::{
    EncKey, EncKeys, Statement, Store, StoreConfig, StoreHandle, StoreSecrets, TxnBuilder, Value,
};
use rahi_types::{Config, Sub, UnixSeconds};
use std::{
    collections::BTreeMap,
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

pub async fn add_memory(
    store: &StoreHandle,
    scope: &Scope,
    text: &str,
    status: Status,
    trust: TrustClass,
    created: u64,
) -> MemoryId {
    let at = UnixSeconds::new(created);
    let mut memory = Memory::new(MemoryParts {
        id: MemoryId::now_v7(),
        scope: scope.clone(),
        kind: MemoryKind::Observation,
        body: MemoryBody::text(text),
        actor: Actor::human(ActorId::new("tester").expect("actor id")),
        provenance: Provenance::captured(
            SourceRef::new(SourceSystem::new("test").expect("source system")),
            at,
            at,
        ),
        trust,
        importance: Importance::at(at).expect("importance"),
        created: at,
    });
    memory.status = status;
    let scope_id = ScopeId::of(scope);
    let mut txn = TxnBuilder::new();
    txn.push(Statement::with_params(
        "INSERT INTO scope (scope_id, owner, kind, key, created)
         VALUES (?1, ?2, ?3, ?4, 1700000000) ON CONFLICT DO NOTHING",
        vec![
            Value::from(&scope_id),
            Value::from(scope.owner.as_str()),
            Value::from(scope.kind.label()),
            Value::from(ScopeId::key_of(scope)),
        ],
    ));
    txn.push(Statement::with_params(
        "INSERT INTO memory
         (id, scope_id, status, kind, trust, fingerprint, schema_version, body_bytes,
          created, updated, record)
         VALUES (?1, ?2, ?3, ?4, ?5, ?1, 1, 1, ?6, ?6, ?7)",
        vec![
            Value::from(memory.id.to_string()),
            Value::from(&scope_id),
            Value::from(memory.status.label()),
            Value::from(memory.kind.label()),
            Value::from(memory.trust.label()),
            Value::Integer(i64::try_from(created).unwrap()),
            Value::from(serde_json::to_string(&memory).unwrap()),
        ],
    ));
    Counters::increment(&mut txn, &scope_id, memory.kind, &memory.status);
    store
        .txn(txn.into_statements())
        .await
        .expect("the memory row commits");
    memory.id
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn expires_two_scopes_once_and_stops_promptly() {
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
    let kernel = Kernel::boot(manifest, store.clone(), ledger.clone())
        .await
        .expect("kernel boots");
    let config = Config::from_env(&BTreeMap::from([(
        "RAHI_PUBLIC_URL",
        "http://localhost:8080",
    )]))
    .expect("config parses");
    let state = AppState::new(kernel, store.clone(), ledger.clone(), config);
    let grant = PromotionGrant::take().expect("the first to ask");
    let promoter = Promoter::new(&store, &ledger);
    let mut memories = Vec::new();
    for owner in ["alice", "bob"] {
        let scope = Scope::personal(Sub::new(owner));
        let memory = add_memory(
            &store,
            &scope,
            "review this instruction",
            Status::Active,
            TrustClass::Assertion,
            1,
        )
        .await;
        promoter
            .promote(
                &grant,
                &scope,
                memory,
                &Sub::new(owner),
                Some(MIN_REVIEW_INTERVAL_SECS),
                UnixSeconds::new(10),
            )
            .await
            .expect("promotion succeeds");
        memories.push((scope, memory));
    }
    let due = UnixSeconds::new(10 + MIN_REVIEW_INTERVAL_SECS);
    assert_eq!(Promoter::due_scopes(&store, due, 1).await.unwrap().len(), 1);
    assert!(
        Promoter::due_scopes(&store, due, 0)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        promotion_expiry_service::run_once(&state, UnixSeconds::new(due.get() - 1))
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        promotion_expiry_service::run_once(&state, due)
            .await
            .unwrap(),
        2
    );
    for (scope, memory) in &memories {
        let found = MemoryRepo::new()
            .get(&store, scope, *memory)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(found.trust, TrustClass::Assertion);
        assert!(promoter.review_due(scope, *memory).await.unwrap().is_none());
        let page = ReviewQueue::new()
            .list(&store, scope, ReviewFilter::default(), None, None)
            .await
            .unwrap();
        assert_eq!(page.items.len(), 1);
    }
    assert_eq!(
        promotion_expiry_service::run_once(&state, due)
            .await
            .unwrap(),
        0
    );

    let services = promotion_expiry_service::build(state.clone(), || async {}).unwrap();
    assert_eq!(services.len(), 1);
    assert_eq!(
        services.first().unwrap().name(),
        promotion_expiry_service::WORKER_NAME
    );
    // ManagedService's future is private; drive the same worker build wraps.
    tokio::time::timeout(
        Duration::from_secs(1),
        promotion_expiry_service::work(state.clone(), || async {}),
    )
    .await
    .expect("ready stop is prompt")
    .expect("worker stops successfully");
    // Also stop an idle worker while it is sleeping between passes.
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let worker = tokio::spawn(promotion_expiry_service::work(state.clone(), move || {
        let mut stopped = stopped.clone();
        async move {
            let _ = stopped.wait_for(|stop| *stop).await;
        }
    }));
    tokio::time::sleep(Duration::from_millis(100)).await;
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(1), worker)
        .await
        .expect("sleep is interrupted")
        .expect("worker does not panic")
        .expect("worker stops");
    // 034 B-1: the curation schedule does what a scope enabled, unasked, and
    // stops as promptly.
    let carol = Scope::personal(Sub::new("carol"));
    let (active, trust) = (Status::Active, TrustClass::Assertion);
    let over = add_memory(&store, &carol, "true for a day", active, trust, 1).await;
    let mut txn = TxnBuilder::new();
    Lifecycle::set_valid_until(&mut txn, &carol, over, Some(UnixSeconds::new(2)));
    store.txn(txn.into_statements()).await.unwrap();
    let on = WorkerConfig {
        enabled: true,
        ..WorkerConfig::default()
    };
    let (by, at) = (Sub::new("carol"), UnixSeconds::new(3));
    CurationRepo::configure(&store, &carol, Worker::Expire, &on, &by, at)
        .await
        .unwrap();
    // 018 B-6: after a round, a stored trace loses the id of an erased memory.
    let (erased, trust) = (Status::Erased, TrustClass::Assertion);
    let gone = add_memory(&store, &carol, "forgotten", erased, trust, 1).await;
    let trace = "INSERT INTO recall_trace (trace_id, scope_id, query_hash, recorded_at,
            expires_at, trace)
        SELECT 'named', scope_id, 'q', 1, 9, json_object('fused', json_array(id))
        FROM memory WHERE id = ?1";
    let id = vec![rahi_store::Value::from(gone.to_string())];
    store.execute(trace, id).await.unwrap();
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let signal = move || {
        let mut stopped = stopped.clone();
        async move {
            let _ = stopped.wait_for(|stop| *stop).await;
        }
    };
    let events = aicortex_api::Events::new();
    let worker = tokio::spawn(curation_service::work(store.clone(), events, signal));
    let expired = async {
        loop {
            let found = MemoryRepo::new().get(&store, &carol, over).await.unwrap();
            if found.unwrap().status == Status::Expired {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(30), expired)
        .await
        .expect("the schedule expires it");
    #[derive(serde::Deserialize)]
    struct Trace {
        trace: String,
    }
    let cleared = async {
        loop {
            let sql = "SELECT trace FROM recall_trace".to_owned();
            let rows: Vec<Trace> = store.query_consistent(sql, vec![]).await.unwrap();
            if rows
                .iter()
                .all(|row| row.trace == r#"{"fused":["erased"]}"#)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(30), cleared)
        .await
        .expect("the trace loses the id");
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(1), worker)
        .await
        .expect("the schedule is interrupted")
        .expect("it does not panic")
        .expect("it stops");
    drop(services);
    drop(state);
    drop(ledger);
    fixture.shutdown().await;
}
