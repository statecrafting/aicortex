//! The operator's routes over the scopes and the work given up (spec 043 B-3,
//! FR-003), against the cell's real migrations.
#![forbid(unsafe_code)]
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

use std::collections::{BTreeMap, BTreeSet};
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::time::Duration;

use aicortex::Aicortex;
use aicortex_ingest::upload::Staging;
use aicortex_store::curation_tables::{Worker, WorkerConfig};
use aicortex_store::query_capture::CaptureSetting;
use aicortex_store::{
    CurationRepo, DeadCounts, Lifecycle, QueryCaptureRepo, ScopeId, actionable_dead_letters,
    requeue_dead_letters,
};
use aicortex_types::{
    Actor, ActorId, Importance, Memory, MemoryBody, MemoryId, MemoryKind, MemoryParts, Provenance,
    Scope, SourceRef, SourceSystem, TrustClass,
};
use rahi_cli::Cell;
use rahi_edge::AppState;
use rahi_kernel::{Kernel, Manifest};
use rahi_ledger::{Ledger, LedgerSigner};
use rahi_store::{
    EncKey, EncKeys, ProcessingKey, ReceiptKey, Statement, Store, StoreConfig, StoreHandle,
    StoreSecrets, TxnBuilder, Work,
};
use rahi_types::{Config, Principal, Role, Sub, UnixSeconds};
use reqwest::Method;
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

async fn state_of(store: &StoreHandle, data: &Path) -> AppState {
    let manifest = Manifest::parse(Aicortex::MANIFEST).expect("the manifest parses");
    let hash = manifest.hash().expect("manifest hashes");
    let signer = LedgerSigner::from_seed([31; 32]);
    let ledger = Ledger::open(store.clone(), signer, hash).await.unwrap();
    let kernel = Kernel::boot(manifest, store.clone(), ledger.clone())
        .await
        .expect("kernel boots");
    let env = BTreeMap::from([
        ("RAHI_PUBLIC_URL", "http://localhost:8080"),
        ("RAHI_DATA_DIR", data.to_str().unwrap()),
    ]);
    let config = Config::from_env(&env).expect("config parses");
    AppState::new(kernel, store.clone(), ledger, config)
}

/// The operator's routes as the chassis serves them to the person `sub`.
fn for_person(state: &AppState, sub: &str) -> axum::Router {
    let principal = Principal {
        sub: Sub::new(sub),
        email: None,
        email_verified: false,
        roles: BTreeSet::new(),
        issued_at: UnixSeconds::new(1),
    };
    let env = BTreeMap::<String, String>::new();
    aicortex::operator_router(state.clone(), &env).layer(axum::Extension(principal))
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
    post(format!("{origin}/dead-letters/requeue"), body).await
}

async fn post(url: String, body: Value) -> (u16, Value) {
    let response = reqwest::Client::default()
        .post(url)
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
    let (node, directory) = opened().await;
    let store = node.handle();
    plant(&store).await;
    let state = state_of(&store, directory.path()).await;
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
            "dead_letters": { "embedding": 3, "extraction": 1 }, "dead_deliveries": 0,
            "reports": 0,
            "report_lines": 0,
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
    for path in [
        "scopes",
        "dead-letters?scope_id=one",
        "operator/scopes",
        "runs?scope_id=one",
        "curation",
    ] {
        assert_eq!(get(format!("{public}/{path}")).await.0, 404, "{path}");
    }
    let refused = requeue(&public, json!({ "scope_id": "two" })).await;
    assert_eq!(refused.0, 404);
    node.shutdown().await.expect("the node stops");
}

/// B-6, D-20: work of a replaced model, whose memory waits in quarantine where no
/// re-embedding pass takes it, stays in the queue's count and not in this one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b6_only_work_that_can_be_put_back_counts_as_actionable() {
    let (node, _directory) = opened().await;
    let store = node.handle();
    plant(&store).await;
    let minute = Duration::from_secs(60);
    let count = || actionable_dead_letters(&store, 2, minute);
    let dead = |embedding, extraction| DeadCounts {
        embedding,
        extraction,
    };
    assert_eq!(count().await.unwrap(), (dead(3, 1), true));
    // An extractor that has moved on, and a walk that had no time.
    let later = actionable_dead_letters(&store, 3, minute).await.unwrap();
    assert_eq!(later, (dead(3, 0), true));
    let cut = actionable_dead_letters(&store, 2, Duration::ZERO).await;
    assert_eq!(cut.unwrap(), (dead(0, 0), false));

    let quarantined = "INSERT INTO memory (id, scope_id, status, kind, trust, fingerprint,
            schema_version, body_bytes, created, updated, record)
         VALUES ('m-a', 'one', 'quarantined', 'fact', 'assertion', 'f2', 1, 1, 1, 1, '{}')";
    store.txn(vec![Statement::new(quarantined)]).await.unwrap();
    for scope in ["one", "two"] {
        requeue_dead_letters(&store, scope, 2, None, UnixSeconds::new(9))
            .await
            .unwrap();
    }
    assert_eq!(count().await.unwrap(), (dead(0, 0), true));
    assert_eq!(DeadCounts::read(&store, "one").await.unwrap(), dead(1, 0));
    node.shutdown().await.unwrap();
}

/// D-36 of 045: dead deliveries of open requests are counted and put back, one
/// revision or a whole scope, and the answers name nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_operator_puts_dead_deliveries_back() {
    const P: &str = "0194f0a4-7c1e-7b3a-9d53-0c6f1a2b3c4d";
    let (node, directory) = opened().await;
    let store = node.handle();
    let mut rows = vec![Statement::new(PLANTED[0])];
    for (scope, request, work, dead) in [
        ("one", P, "open", 1),
        ("one", "second", "accepted", 1),
        ("one", "closed", "cancelled", 1),
        ("one", "waiting", "open", 0),
        ("two", "elsewhere", "open", 1),
    ] {
        rows.push(Statement::with_params(
            "INSERT INTO coordination_request (scope_id, request_id, revision, version,
                 conversation, created_by, work, stopped, content, created, changed)
             VALUES (?1, ?2, 1, 1, 'talk', 'sub', ?3, 0, '{}', 1, 1)",
            vec![scope.into(), request.into(), work.into()],
        ));
        rows.push(Statement::with_params(
            "INSERT INTO coordination_delivery (scope_id, request_id, revision, recipient,
                 repository, state, changed, attempts, dead)
             VALUES (?1, ?2, 1, 0, 'site', 'pending', 1, 12, ?3)",
            vec![
                scope.into(),
                request.into(),
                rahi_store::Value::Integer(dead),
            ],
        ));
    }
    store.txn(rows).await.unwrap();
    let state = state_of(&store, directory.path()).await;
    let env = BTreeMap::<String, String>::new();
    let origin = served(aicortex::operator_router(state.clone(), &env)).await;
    let url = format!("{origin}/coordination/requeue");

    let (_, scopes) = get(format!("{origin}/scopes")).await;
    let counted = scopes["scopes"].as_array().unwrap().iter();
    let counted = counted.map(|scope| scope["dead_deliveries"].clone());
    assert_eq!(counted.collect::<Vec<_>>(), [2, 0, 1]);

    let said = |requeued: u32, dead: u32| {
        let told = json!({ "scope_id": "one", "requeued": requeued, "limit": 200,
            "dead_deliveries": dead });
        (200, told)
    };
    let one = json!({ "scope_id": "one", "request": { "id": P, "revision": 1 } });
    assert_eq!(post(url.clone(), one.clone()).await, said(1, 1));
    assert_eq!(post(url.clone(), one).await, said(0, 1));
    let newer = json!({ "scope_id": "one", "request": { "id": P, "revision": 2 } });
    assert_eq!(post(url.clone(), newer).await, said(0, 1));
    assert_eq!(
        post(url.clone(), json!({ "scope_id": "one" })).await,
        said(1, 0)
    );
    let (_, nowhere) = post(url.clone(), json!({ "scope_id": "nowhere" })).await;
    assert_eq!(
        (&nowhere["requeued"], &nowhere["dead_deliveries"]),
        (&0.into(), &0.into())
    );

    for wrong in [
        json!({ "scope_id": "two", "request": { "id": "elsewhere", "revision": 1 } }),
        json!({ "scope_id": "two", "request": { "id": P } }),
        json!({ "scope_id": "two", "recipient": 0 }),
    ] {
        let (status, told) = post(url.clone(), wrong).await;
        assert!((400..500).contains(&status), "{status}");
        assert!(!told.to_string().contains("elsewhere"), "{told}");
    }
    let (_, scopes) = get(format!("{origin}/scopes")).await;
    assert_eq!(scopes["scopes"][2]["dead_deliveries"], 1);

    let public = served(Aicortex::routes(state)).await;
    let refused = post(
        format!("{public}/coordination/requeue"),
        json!({ "scope_id": "two" }),
    );
    assert_eq!(refused.await.0, 404);
    node.shutdown().await.expect("the node stops");
}

const EXPORT: &[u8] = include_bytes!("../../../crates/aicortex-ingest/testdata/exports/flat.json");

/// A memory of `scope` whose end has passed, with the expiry worker on.
async fn plant_due(store: &StoreHandle, scope: &Scope) -> MemoryId {
    let at = UnixSeconds::new(2);
    let memory = Memory::new(MemoryParts {
        id: MemoryId::now_v7(),
        scope: scope.clone(),
        kind: MemoryKind::Observation,
        body: MemoryBody::text("The pass is green."),
        actor: Actor::human(ActorId::new("tester").unwrap()),
        provenance: Provenance::captured(
            SourceRef::new(SourceSystem::new("test").unwrap()),
            at,
            at,
        ),
        trust: TrustClass::Assertion,
        importance: Importance::at(at).unwrap(),
        created: at,
    });
    let id = ScopeId::of(scope);
    let mut txn = TxnBuilder::new();
    aicortex_store::ScopeRepo::ensure(&mut txn, scope, at);
    txn.push(Statement::with_params(
        "INSERT INTO memory (id, scope_id, status, kind, trust, fingerprint, schema_version,
             body_bytes, created, updated, record)
         VALUES (?1, ?2, 'active', 'observation', 'assertion', ?1, 1, 10, 2, 2, ?3)",
        vec![
            memory.id.to_string().into(),
            id.as_str().into(),
            serde_json::to_string(&memory).unwrap().into(),
        ],
    ));
    txn.push(Statement::with_params(
        "INSERT INTO scope_counter (scope_id, kind, status, count)
         VALUES (?1, 'observation', 'active', 1)",
        vec![id.as_str().into()],
    ));
    Lifecycle::set_valid_until(&mut txn, scope, memory.id, Some(UnixSeconds::new(3)));
    store.txn(txn.into_statements()).await.unwrap();
    let on = WorkerConfig {
        enabled: true,
        ..WorkerConfig::default()
    };
    CurationRepo::configure(store, scope, Worker::Expire, &on, &scope.owner, at)
        .await
        .unwrap();
    memory.id
}

/// The owner's decision of 2026-12-27: an operator starts and undoes runs in
/// their own scopes only, and sees the runs of others by id and counts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b3_an_operator_controls_the_runs_of_their_own_scopes_only() {
    let (node, directory) = opened().await;
    let store = node.handle();
    let own = Scope::personal(Sub::new("sub-op"));
    let other = Scope::personal(Sub::new("sub-other"));
    let mine = plant_due(&store, &own).await;
    let theirs = plant_due(&store, &other).await;
    let state = state_of(&store, directory.path()).await;
    let origin = served(for_person(&state, "sub-op")).await;
    let elsewhere = served(for_person(&state, "sub-other")).await;
    let status_of = async |id: MemoryId| {
        #[derive(serde::Deserialize)]
        struct Row {
            status: String,
        }
        let rows: Vec<Row> = store
            .query(
                "SELECT status FROM memory WHERE id = ?1",
                vec![id.to_string().into()],
            )
            .await
            .unwrap();
        rows[0].status.clone()
    };

    // A pass runs in the operator's own scope and in no other.
    let named = format!("{origin}/curation/run?owner=sub-other");
    assert_eq!(post(named, Value::Null).await.0, 404);
    assert_eq!(status_of(theirs).await, "active");
    let (status, said) = post(format!("{origin}/curation/run"), Value::Null).await;
    assert_eq!(status, 200, "{said}");
    assert_eq!((&said["ran"], &said["failed"]), (&1.into(), &0.into()));
    assert_eq!(status_of(mine).await, "expired");
    assert_eq!(status_of(theirs).await, "active");

    // The other person's run is seen by id and counts, and stays.
    post(format!("{elsewhere}/curation/run"), Value::Null).await;
    let theirs_id = ScopeId::of(&other);
    let (status, seen) = get(format!("{origin}/runs?scope_id={}", theirs_id.as_str())).await;
    assert_eq!(status, 200, "{seen}");
    let run = &seen["curation"][0];
    assert_eq!(
        (&run["worker"], &run["state"], &run["retired"]),
        (&"expire".into(), &"completed".into(), &1.into())
    );
    assert!(!seen.to_string().contains("green"), "{seen}");
    let theirs_run = run["run_id"].as_str().unwrap();
    for query in ["", "?owner=sub-other"] {
        let url = format!("{origin}/curation/{theirs_run}/undo{query}");
        assert_eq!(post(url, Value::Null).await.0, 404, "{query}");
    }
    assert_eq!(status_of(theirs).await, "expired");

    // Their own run is undone.
    let (_, shown) = get(format!("{origin}/curation")).await;
    let run = shown["runs"][0]["id"].as_str().unwrap();
    let (status, undone) = post(format!("{origin}/curation/{run}/undo"), Value::Null).await;
    assert_eq!((status, &undone["restored"]), (200, &1.into()), "{undone}");
    assert_eq!(status_of(mine).await, "active");

    // A source run: refused for another's scope, driven to its end in one's own.
    let staging = Staging::new(directory.path().join("uploads"));
    let upload = staging.put(&own, EXPORT).unwrap();
    let start = format!("{origin}/sources/chat-export/runs");
    let mut asked = json!({
        "options": { "upload": upload.as_str() },
        "scope": { "kind": "personal", "owner": "sub-other" },
    });
    assert_eq!(post(start.clone(), asked.clone()).await.0, 404);
    asked.as_object_mut().unwrap().remove("scope");
    let (status, started) = post(start.clone(), asked).await;
    assert_eq!(status, 202, "{started}");
    let run = started["run_id"].as_str().unwrap();
    let mut state = Value::Null;
    for _ in 0..200 {
        state = get(format!("{start}/{run}")).await.1["state"].clone();
        if state != "running" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(state, "completed");
    let not_theirs = format!("{elsewhere}/sources/chat-export/runs/{run}");
    assert_eq!(get(not_theirs).await.0, 404);
    let url = format!("{origin}/runs?scope_id={}", ScopeId::of(&own).as_str());
    let (_, seen) = get(url).await;
    assert_eq!(seen["sources"][0]["run_id"], run);
    assert!(
        seen["sources"][0]["admitted"].as_i64().unwrap() > 0,
        "{seen}"
    );
    node.shutdown().await.expect("the node stops");
}

/// 041 B-11, FR-008: an operator exports the archive and the captured queries of
/// their own scopes; of the queries, one Decision names the operator and the count.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b3_an_operator_exports_and_sees_the_state_of_their_own_scopes_only() {
    let (node, directory) = opened().await;
    let store = node.handle();
    let own = Scope::personal(Sub::new("sub-op"));
    let other = Scope::personal(Sub::new("sub-other"));
    let at = aicortex_embed::unix_now();
    for scope in [&own, &other] {
        plant_due(&store, scope).await;
        let on = CaptureSetting {
            enabled: true,
            ..CaptureSetting::default()
        };
        QueryCaptureRepo::configure(&store, scope, on, &scope.owner, at)
            .await
            .unwrap();
        for query in ["where is the pass", "which note is green"] {
            QueryCaptureRepo::capture(&store, scope, query, &json!({}), &[], &[], at)
                .await
                .unwrap();
        }
    }
    let state = state_of(&store, directory.path()).await;
    let origin = served(for_person(&state, "sub-op")).await;
    let ask = async |path: &str| {
        let url = format!("{origin}/{path}");
        reqwest::Client::default().post(url).send().await.unwrap()
    };
    let decided = async || {
        #[derive(serde::Deserialize)]
        struct Row {
            decision: String,
        }
        let sql = "SELECT decision FROM decision_outbox
            WHERE decision_id LIKE 'query_capture.export-%'";
        let rows: Vec<Row> = store.query(sql, vec![]).await.unwrap();
        rows.into_iter()
            .map(|row| serde_json::from_str::<Value>(&row.decision).unwrap())
            .collect::<Vec<_>>()
    };

    let refused = ask("query-capture/export?owner=sub-other").await;
    assert_eq!(refused.status(), 404);
    assert!(decided().await.is_empty());

    let answer = ask("query-capture/export").await;
    assert_eq!(answer.status(), 200);
    assert_eq!(answer.headers()["cache-control"], "no-store");
    let named = answer.headers()["x-aicortex-decision"].clone();
    let text = answer.text().await.unwrap();
    let rows: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let asked: BTreeSet<_> = rows.iter().map(|row| row["query"].as_str()).collect();
    assert_eq!(rows.len(), 2);
    assert_eq!(
        asked,
        BTreeSet::from([Some("where is the pass"), Some("which note is green")])
    );
    let decisions = decided().await;
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0]["id"], named.to_str().unwrap());
    assert_eq!(decisions[0]["actor"], "sub-op");
    assert_eq!(decisions[0]["payload"]["rows"], 2);
    assert!(!decisions[0].to_string().contains("green"), "no query text");

    // 041 B-7, D-6: the privacy state, with the capture of the person's own scopes.
    let url = format!("{origin}/status");
    let status = reqwest::get(url).await.unwrap();
    assert_eq!(status.status(), 200);
    let status: Value = status.json().await.unwrap();
    assert_eq!(status["egress"], json!([]));
    let kept = status["query_capture"].as_array().unwrap();
    assert_eq!(kept.len(), 1, "{status}");
    assert_eq!(kept[0]["scope_id"], ScopeId::of(&own).as_str());
    assert_eq!(kept[0]["held"], 2);

    // The archive holds the memory of the scope and no captured query.
    let archive = ask("scopes/personal/export").await;
    assert_eq!(archive.status(), 200);
    assert_eq!(archive.headers()["content-type"], "application/x-tar");
    let bytes = archive.bytes().await.unwrap();
    let holds = |text: &str| {
        bytes
            .windows(text.len())
            .any(|part| part == text.as_bytes())
    };
    assert!(holds("The pass is green."));
    assert!(!holds("which note is green") && !holds("sub-other"));
    node.shutdown().await.expect("the node stops");
}

/// Every method and path under `/operator`. A route that a crate adds to a list
/// mounted here fails the test below until it is reviewed and named.
const ROUTES: &[&str] = &[
    "DELETE /sources/{id}/runs/{run}",
    "GET /curation",
    "GET /dead-letters",
    "GET /embedding/status",
    "GET /runs",
    "GET /scopes",
    "GET /sources/{id}/runs/{run}",
    "GET /status",
    "POST /coordination/requeue",
    "POST /curation/run",
    "POST /curation/{run}/undo",
    "POST /dead-letters/requeue",
    "POST /embedding/activate",
    "POST /embedding/drop",
    "POST /embedding/reembed",
    "POST /erasure/reconcile",
    "POST /query-capture/export",
    "POST /scopes/{id}/export",
    "POST /sources/{id}/runs",
];

/// What `router` answers, as `METHOD path`: the paths from its debug text, since
/// axum lists them nowhere else, and the methods from the `Allow` of a refusal.
async fn mounted(router: axum::Router) -> BTreeSet<String> {
    let text = format!("{router:?}");
    let paths: BTreeSet<_> = text
        .split('"')
        .filter(|part| part.starts_with('/'))
        .collect();
    let origin = served(router).await;
    let client = reqwest::Client::default();
    let mut found = BTreeSet::new();
    for path in paths {
        let sent = client.request(Method::OPTIONS, format!("{origin}{}", filled(path)));
        let answer = sent.send().await.unwrap();
        // axum's own entries for its fallback: nothing is mounted there.
        if answer.status() == 404 {
            continue;
        }
        assert_eq!(answer.status(), 405, "{path}");
        let allowed = answer.headers()["allow"].to_str().unwrap();
        for method in allowed.split(',').filter(|method| *method != "HEAD") {
            found.insert(format!("{method} {path}"));
        }
    }
    found
}

/// `path` with a value in the place of each parameter.
fn filled(path: &str) -> String {
    path.replace(['{', '}'], "")
}

/// B-3: these are the operator's routes and no other, and behind the chassis's
/// gate a person without the operator role is refused on each.
///
/// The test puts the principal into the request itself and exempts it from the
/// CSRF check, so it does not test the session layer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b3_a_person_without_the_operator_role_is_refused_on_every_route() {
    let (node, directory) = opened().await;
    let state = state_of(&node.handle(), directory.path()).await;
    let role = state.kernel().manifest().auth.operator_role.clone();
    let env = BTreeMap::<String, String>::new();
    let routes = mounted(aicortex::operator_router(state.clone(), &env)).await;
    let named: BTreeSet<_> = ROUTES.iter().map(ToString::to_string).collect();
    assert_eq!(routes, named);

    let gated = |role: &str| {
        let principal = Principal {
            sub: Sub::new("sub-op"),
            email: None,
            email_verified: false,
            roles: BTreeSet::from([Role::new(role)]),
            issued_at: UnixSeconds::new(1),
        };
        rahi_edge::Edge::builder(state.clone())
            .mount_operator("/operator", aicortex::operator_router(state.clone(), &env))
            .csrf_exemption(std::sync::Arc::new(|_: &str, _: &axum::http::HeaderMap| {
                true
            }))
            .build()
            .layer(axum::Extension(principal))
    };
    let person = served(gated("reader")).await;
    let operator = served(gated(&role)).await;
    let client = reqwest::Client::default();
    for route in ROUTES {
        let (method, path) = route.split_once(' ').unwrap();
        let ask = async |origin: &str| {
            let url = format!("{origin}/operator{}", filled(path));
            let method = Method::from_bytes(method.as_bytes()).unwrap();
            client.request(method, url).send().await.unwrap().status()
        };
        assert_eq!(ask(&person).await, 403, "{route}");
        assert_ne!(ask(&operator).await, 403, "{route}");
    }
    node.shutdown().await.expect("the node stops");
}
