//! The operator's routes over the scopes and the work given up (spec 043 B-3,
//! FR-003), against the cell's real migrations.
#![forbid(unsafe_code)]
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

use std::collections::BTreeMap;
use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;

use aicortex::Aicortex;
use rahi_cli::Cell;
use rahi_edge::AppState;
use rahi_kernel::{Kernel, Manifest};
use rahi_ledger::{Ledger, LedgerSigner};
use rahi_store::{
    EncKey, EncKeys, ProcessingKey, ReceiptKey, Statement, Store, StoreConfig, StoreHandle,
    StoreSecrets, TxnBuilder, Work,
};
use rahi_types::{Config, UnixSeconds};
use serde_json::{Value, json};

const PLANTED: [&str; 6] = [
    "INSERT INTO scope (scope_id, owner, kind, key, created)
     VALUES ('one', 'sub-one', 'project', 'secret-plan', 7), ('three', '', 'personal', 'three', 9),
            ('two', 'sub-two', 'personal', '', 8)",
    "INSERT INTO scope_counter (scope_id, kind, status, count)
     VALUES ('one', 'fact', 'active', 3), ('one', 'decision', 'active', 1),
            ('two', 'fact', 'erased', 2)",
    "INSERT INTO review_item (item_id, scope_id, kind, subject, created, state)
     VALUES ('a', 'one', 'quarantine', 'm1', 1, 'open'),
            ('b', 'one', 'stale_memory', 'm3', 1, 'withdrawn')",
    "INSERT INTO embedding_model (model_id, revision, dims, normalized, first_seen, active)
     VALUES ('old', 1, 2, 1, 1, 0), ('new', 2, 2, 1, 1, 1)",
    "INSERT INTO memory (id, scope_id, status, kind, trust, fingerprint, schema_version,
        body_bytes, created, updated, record)
     VALUES ('m-held', 'one', 'quarantined', 'fact', 'assertion', 'f1', 1, 1, 1, 1, '{}')",
    "INSERT INTO curation_run (run_id, scope_id, worker, state, plan_digest, partial,
        planned_retirements, planned_creations, window_used, valve_limit, live_outputs,
        started, finished)
     VALUES ('r', 'one', 'expire', 'completed', 'd', 0, 0, 0, 0, 1, 0, 1, 2)",
];

/// Scope, memory, processor, model or extractor, revision, and why it died.
const DEAD: [(&str, &str, &str, &str, u32, &str); 6] = [
    ("one", "m-a", "embed.r2", "new", 2, "provider_error"),
    ("one", "m-b", "embed.r2", "new", 2, "provider_error"),
    ("one", "m-a", "embed.r1", "old", 1, "model_deactivated"),
    ("one", "m-held", "embed.r2", "new", 2, "quarantined"),
    ("one", "m-a", "extract.r2", "patterns", 2, "extractor"),
    ("two", "m-c", "embed.r2", "new", 2, "provider_error"),
];

fn free_addr() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("free loopback port");
    listener.local_addr().expect("bound address")
}

fn store_config(data_dir: PathBuf) -> StoreConfig {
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

/// A migrated store. A free port can be taken before the node binds it, and a
/// new node can lose its first connection, so the start is tried again.
async fn opened() -> (Store, tempfile::TempDir) {
    let mut last = String::new();
    for _ in 0..5 {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = match Store::open(&store_config(directory.path().join("hiqlite"))).await {
            Ok(store) => store,
            Err(error) => {
                last = error.to_string();
                continue;
            }
        };
        let handle = store.handle();
        let migrated = async {
            handle.migrate(Aicortex::migrations()).await?;
            handle
                .migrate_sets(&[], &Aicortex::migration_sets())
                .await
                .map(|_| ())
        };
        match migrated.await {
            Ok(()) => return (store, directory),
            Err(error) => last = error.to_string(),
        }
        let _ = store.shutdown().await;
    }
    panic!("no store after five attempts: {last}");
}

fn key(index: usize) -> ProcessingKey {
    let (scope, memory, processor, model, revision, _) = DEAD[index];
    let receipt = ReceiptKey::new(scope, aicortex_store::EMBEDDING_NAMESPACE, memory).unwrap();
    ProcessingKey::new(receipt, revision, processor, model).unwrap()
}

async fn plant(store: &StoreHandle) {
    let rows = PLANTED.map(Statement::new).to_vec();
    store.txn(rows).await.expect("the rows commit");
    let mut txn = TxnBuilder::new();
    for (index, (.., class)) in DEAD.iter().enumerate() {
        let key = key(index);
        Work::stage_work(&mut txn, &key, UnixSeconds::new(5));
        for sql in [
            "UPDATE rahi_processing SET state = 'dead', attempt = 3
             WHERE key_digest = ?1 AND processor = ?2",
            "INSERT INTO rahi_processing_attempt (key_digest, revision, processor,
                processor_revision, attempt, holder, outcome, error_class, started_at, ended_at)
             SELECT key_digest, revision, processor, processor_revision, 3, 'h', 'dead', ?3, 6, 6
             FROM rahi_processing WHERE key_digest = ?1 AND processor = ?2",
        ] {
            let mut values = vec![
                key.receipt.key_digest().into(),
                key.processor.as_str().into(),
            ];
            if sql.contains("?3") {
                values.push((*class).into());
            }
            txn.push(Statement::with_params(sql, values));
        }
    }
    store
        .txn(txn.into_statements())
        .await
        .expect("the work commits");
}

async fn state_of(store: &StoreHandle) -> AppState {
    let manifest = Manifest::parse(Aicortex::MANIFEST).expect("the manifest parses");
    let hash = manifest.hash().expect("manifest hashes");
    let signer = LedgerSigner::from_seed([31; 32]);
    let ledger = Ledger::open(store.clone(), signer, hash).await.unwrap();
    let kernel = Kernel::boot(manifest, store.clone(), ledger.clone())
        .await
        .expect("kernel boots");
    let url = BTreeMap::from([("RAHI_PUBLIC_URL", "http://localhost:8080")]);
    let config = Config::from_env(&url).expect("config parses");
    AppState::new(kernel, store.clone(), ledger, config)
}

async fn served(router: axum::Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await });
    origin
}

async fn get(url: String) -> (u16, Value) {
    let response = reqwest::get(url).await.expect("the route answers");
    let status = response.status().as_u16();
    let text = response.text().await.unwrap();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

async fn requeue(origin: &str, body: Value) -> (u16, Value) {
    let response = reqwest::Client::default()
        .post(format!("{origin}/dead-letters/requeue"))
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .expect("the route answers");
    let status = response.status().as_u16();
    let text = response.text().await.unwrap();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b3_the_operator_lists_scopes_and_puts_dead_work_back() {
    let (node, _directory) = opened().await;
    let store = node.handle();
    plant(&store).await;
    let state = state_of(&store).await;
    let env = BTreeMap::<String, String>::new();
    let origin = served(aicortex::operator_router(state.clone(), &env)).await;

    // The scopes, in pages, with their counts and without their names.
    let (status, first) = get(format!("{origin}/scopes?limit=2")).await;
    assert_eq!(status, 200, "{first}");
    assert_eq!(
        first["scopes"][0],
        json!({
            "scope_id": "one", "owner": "sub-one", "kind": "project", "created": 7,
            "memories": { "active": 4 }, "reviews": { "quarantine": 1 },
            "runs": { "completed": 1 },
            "dead_letters": { "embedding": 3, "extraction": 1 },
        })
    );
    assert_eq!(first["scopes"][1]["owner"], Value::Null);
    assert_eq!(first["next"], "three");
    let (_, rest) = get(format!("{origin}/scopes?limit=2&after=three")).await;
    assert_eq!(rest["scopes"].as_array().unwrap().len(), 1);
    assert_eq!(rest["scopes"][0]["memories"], json!({ "erased": 2 }));
    assert_eq!(rest["next"], Value::Null);

    // The dead work of one scope: as many as are counted, one page at a time.
    let mut letters = Vec::new();
    let mut after = String::new();
    loop {
        let url = format!("{origin}/dead-letters?scope_id=one&limit=3&after={after}");
        let (status, page) = get(url).await;
        assert_eq!(status, 200, "{page}");
        letters.extend(page["dead_letters"].as_array().unwrap().clone());
        let Some(next) = page["next"].as_str() else {
            break;
        };
        next.clone_into(&mut after);
    }
    assert_eq!(letters.len(), 4, "{letters:?}");
    for letter in &letters {
        assert_eq!(letter["attempts"], 3);
        assert_eq!(letter["can_requeue"], letter["processor"] != "embed.r1");
    }
    let shown = format!("{first}{rest}{letters:?}");
    for private in ["secret-plan", "m-a", "m-b", "m-held", "m-c"] {
        assert!(!shown.contains(private), "{private}");
    }

    // One piece, then the rest. Work no worker would take stays, and so does
    // the work of another scope.
    let one = letters
        .iter()
        .find(|letter| letter["processor"] == "embed.r2")
        .unwrap();
    let asked = json!({ "scope_id": "one", "id": one["id"] });
    let (status, said) = requeue(&origin, asked.clone()).await;
    assert_eq!((status, &said["requeued"]), (200, &1.into()), "{said}");
    assert_eq!(
        said["dead_letters"],
        json!({ "embedding": 2, "extraction": 1 })
    );
    let (_, again) = requeue(&origin, asked).await;
    assert_eq!(again["requeued"], 0);
    let elsewhere = json!({ "scope_id": "two", "id": letters[0]["id"] });
    assert_eq!(requeue(&origin, elsewhere).await.1["requeued"], 0);
    let (_, said) = requeue(&origin, json!({ "scope_id": "one" })).await;
    assert_eq!(said["requeued"], 2, "{said}");
    assert_eq!(
        said["dead_letters"],
        json!({ "embedding": 1, "extraction": 0 })
    );
    let (_, two) = get(format!("{origin}/dead-letters?scope_id=two")).await;
    assert_eq!(two["dead_letters"].as_array().unwrap().len(), 1);

    // A worker can claim what was put back, and the attempts are kept.
    let claims = Work::next(
        &store,
        aicortex_store::EMBEDDING_NAMESPACE,
        "embed.r2",
        "test",
        std::time::Duration::from_secs(60),
        UnixSeconds::new(10),
        10,
    )
    .await
    .expect("the work is claimed");
    assert_eq!(claims.len(), 2);
    assert!(claims.iter().all(|claim| claim.attempt == 4));

    // A scope that does not exist has no dead work, and a typo is refused.
    let (status, none) = get(format!("{origin}/dead-letters?scope_id=nowhere")).await;
    assert_eq!((status, &none["dead_letters"]), (200, &json!([])));
    for path in ["scopes?limit=0", "scopes?limit=201", "scopes?lmit=1"] {
        let (status, _) = get(format!("{origin}/{path}")).await;
        assert!((400..500).contains(&status), "{path}: {status}");
    }
    let typo = json!({ "scope_id": "two", "di": "x" });
    assert!((400..500).contains(&requeue(&origin, typo).await.0));

    // FR-003: the public router has none of them.
    let public = served(Aicortex::routes(state)).await;
    for path in ["scopes", "dead-letters?scope_id=one", "operator/scopes"] {
        assert_eq!(get(format!("{public}/{path}")).await.0, 404, "{path}");
    }
    let refused = requeue(&public, json!({ "scope_id": "two" })).await;
    assert_eq!(refused.0, 404);
    node.shutdown().await.expect("the node stops");
}
