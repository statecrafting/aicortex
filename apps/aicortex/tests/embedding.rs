//! The embedding pipeline at the application boundary (spec 015 B-2, B-3,
//! AC-2, FR-003, FR-005).
//!
//! The library crate tests cover the worker, the registry, and the report
//! readers against a hand-built schema. These tests run the application
//! seams the chassis calls, against the cell's real migrations:
//!
//! - the preflight check (`app.embedding`): the named capability failure,
//!   the AC-2 report lines, and the dead-letter warning;
//! - the managed services: which are mounted, that the worker embeds a
//!   staged memory once a model is activated after boot, that the gauges
//!   follow the queue, and that both services return `Ok` on shutdown and
//!   never before it;
//! - the re-embed route's dry run (spec 049 B-2);
//! - the operator's route of spec 014 B-12.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

use std::collections::BTreeMap;
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use aicortex::Aicortex;
use aicortex::embedding_preflight;
use aicortex::embedding_service::{self, Gauges, METRICS_NAME, WORKER_NAME};
use aicortex_embed::static_model::EMBEDDINGS_TENSOR;
use aicortex_embed::{
    Billing, EmbeddingConfig, EmbeddingPreflight, EmbeddingProvider, ModelId, ModelRegistry,
    ModelRevision, NoTransport, activate_first, operator, stage_embedding,
};
use aicortex_store::{FirstModel, activate_first_model};
use aicortex_types::{
    Actor, ActorId, Importance, Memory, MemoryBody, MemoryId, MemoryKind, MemoryParts, Provenance,
    Scope, SourceRef, SourceSystem, TrustClass,
};
use rahi_cli::{AppOutcome, Cell};
use rahi_edge::AppState;
use rahi_kernel::{Egress, Governed, Kernel, Manifest};
use rahi_ledger::{Ledger, LedgerSigner};
use rahi_store::{
    EncKey, EncKeys, FailureDetail, RetryPolicy, Store, StoreConfig, StoreHandle, StoreSecrets,
    TxnBuilder, Value, Work,
};
use rahi_types::{Config, Principal, Sub, UnixSeconds};
use ring::digest::{SHA256, digest};
use safetensors::Dtype;
use safetensors::tensor::TensorView;
use serde::Deserialize;
use tokio::sync::watch;

const SHIPPED_MANIFEST: &str = include_str!("../manifest.toml");

const TOKENIZER: &str = r#"{
  "normalizer": {"type": "BertNormalizer", "lowercase": true},
  "pre_tokenizer": {"type": "BertPreTokenizer"},
  "model": {"type": "WordPiece", "unk_token": "[UNK]",
            "vocab": {"[UNK]": 0, "red": 1, "green": 2}}
}"#;

const SCOPE: &str = "scope-a";

fn free_addr() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("free loopback port");
    listener.local_addr().expect("bound address")
}

/// How many times the fixture store is set up before a race fails the test.
const SETUP_ATTEMPTS: usize = 5;

/// Whether a failed open lost a port `free_addr` chose to another socket:
/// the probe listener is released before the node binds, so under a parallel
/// run another test can take the port in between.
fn lost_its_port(error: &rahi_types::Error) -> bool {
    error.message().contains("Address already in use")
}

/// Whether a statement on a just-opened node failed because the node's own
/// client lost its first connection, which hiqlite reports as an ambiguous
/// `request timed out`.
fn first_contact_timed_out(error: &rahi_types::Error) -> bool {
    error.message().contains("request timed out")
}

/// The cell's migrations and the chassis sets.
async fn migrate(handle: &StoreHandle) -> Result<(), rahi_types::Error> {
    handle.migrate(Aicortex::migrations()).await?;
    handle
        .migrate_sets(&[], &Aicortex::migration_sets())
        .await?;
    Ok(())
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

struct Fixture {
    store: Store,
    directory: tempfile::TempDir,
}

impl Fixture {
    /// A single-voter node with the cell's migrations and the chassis sets.
    ///
    /// The open and the migrations are one attempt, retried in a fresh
    /// directory on fresh ports a bounded number of times for the fixture's
    /// two races (see `lost_its_port` and `first_contact_timed_out`). Any
    /// other failure is the test's.
    async fn migrated() -> Self {
        let mut last = None;
        for _ in 0..SETUP_ATTEMPTS {
            let directory = tempfile::tempdir().expect("temporary store directory");
            let config = store_config(directory.path().join("hiqlite"));
            let store = match Store::open(&config).await {
                Ok(store) => store,
                Err(error) if lost_its_port(&error) => {
                    last = Some(error);
                    continue;
                }
                Err(error) => panic!("single-voter store: {error}"),
            };
            match migrate(&store.handle()).await {
                Ok(()) => return Self { store, directory },
                Err(error) if first_contact_timed_out(&error) => {
                    let _ = store.shutdown().await;
                    last = Some(error);
                }
                Err(error) => panic!("the cell's migrations and the chassis sets apply: {error}"),
            }
        }
        panic!(
            "the fixture store is ready after {SETUP_ATTEMPTS} attempts on fresh ports: {}",
            last.expect("a retried failure was recorded")
        )
    }

    fn handle(&self) -> StoreHandle {
        self.store.handle()
    }

    fn models_dir(&self) -> PathBuf {
        self.directory.path().join("models")
    }

    async fn shutdown(self) {
        self.store.shutdown().await.expect("the node stops");
    }
}

fn sha(bytes: &[u8]) -> String {
    digest(&SHA256, bytes)
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn weights() -> Vec<u8> {
    let data: Vec<u8> = [9.0_f32, 9.0, 1.0, 0.0, 0.0, 1.0]
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect();
    let view = TensorView::new(Dtype::F32, vec![3, 2], &data).expect("view");
    safetensors::serialize([(EMBEDDINGS_TENSOR, view)], None).expect("serialize")
}

/// A local configuration whose artifacts are present and match their pins.
fn local_env(models: &Path) -> BTreeMap<String, String> {
    std::fs::create_dir_all(models).expect("models directory");
    std::fs::write(models.join("model.safetensors"), weights()).expect("weights");
    std::fs::write(models.join("tokenizer.json"), TOKENIZER).expect("tokenizer");
    [
        ("AICORTEX_EMBED_MODEL", "static-fixture"),
        ("AICORTEX_EMBED_DIMS", "2"),
        ("AICORTEX_EMBED_MODELS_DIR", models.to_str().expect("utf-8")),
        ("AICORTEX_EMBED_WEIGHTS_FILE", "model.safetensors"),
        (
            "AICORTEX_EMBED_WEIGHTS_URL",
            "https://models.example/m.safetensors",
        ),
        ("AICORTEX_EMBED_WEIGHTS_SHA256", &sha(&weights())),
        ("AICORTEX_EMBED_TOKENIZER_FILE", "tokenizer.json"),
        (
            "AICORTEX_EMBED_TOKENIZER_URL",
            "https://models.example/tokenizer.json",
        ),
        (
            "AICORTEX_EMBED_TOKENIZER_SHA256",
            &sha(TOKENIZER.as_bytes()),
        ),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_owned(), value.to_owned()))
    .collect()
}

fn remote_env(endpoint: &str) -> BTreeMap<String, String> {
    [
        ("AICORTEX_EMBED_PROVIDER", "remote"),
        ("AICORTEX_EMBED_MODEL", "remote-model"),
        ("AICORTEX_EMBED_DIMS", "8"),
        ("AICORTEX_EMBED_ENDPOINT", endpoint),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_owned(), value.to_owned()))
    .collect()
}

fn no_env() -> BTreeMap<String, String> {
    BTreeMap::new()
}

fn shipped_manifest() -> Manifest {
    Manifest::parse(SHIPPED_MANIFEST).expect("the shipped manifest parses")
}

fn granting_manifest(host: &str) -> Manifest {
    Manifest::parse(&format!(
        r#"
schema_version = "1.0.0"

[app]
name = "aicortex"
org = "statecrafting"

[resources]
egress = ["{host}"]

[[capabilities]]
id = "embedding-egress"
kind = "http.egress"
resource = "{host}"

[services.embedding]
capabilities = ["embedding-egress"]

[ledger]
schema_version = "1.0.0"
max_record_bytes = 65536

[observability]
metrics_path = "/metrics"
otel = false

[auth]
operator_role = "aicortex_operator"

[contract]
version = "0.1.0"
"#
    ))
    .expect("manifest parses")
}

fn test_model() -> ModelRevision {
    ModelRevision {
        model_id: ModelId::new("test-model").expect("model id"),
        revision: 1,
        dims: 2,
        normalized: true,
        first_seen: UnixSeconds::new(1),
        active: true,
    }
}

fn memory(text: &str) -> Memory {
    let at = UnixSeconds::new(2);
    Memory::new(MemoryParts {
        id: MemoryId::now_v7(),
        scope: Scope::personal(Sub::new("alice")),
        kind: MemoryKind::Observation,
        body: MemoryBody::text(text),
        actor: Actor::human(ActorId::new("tester").expect("actor id")),
        provenance: Provenance::captured(
            SourceRef::new(SourceSystem::new("test").expect("source system")),
            at,
            at,
        ),
        trust: TrustClass::Assertion,
        importance: Importance::at(at).expect("importance"),
        created: at,
    })
}

async fn insert_scope(store: &StoreHandle) {
    store
        .execute(
            "INSERT INTO scope (scope_id, owner, kind, key, created) VALUES (?1, 'alice', 'personal', '', 1)",
            vec![Value::from(SCOPE)],
        )
        .await
        .expect("scope inserts");
}

/// A live memory row in the real schema, as capture would leave it.
async fn insert_memory(store: &StoreHandle, memory: &Memory) {
    let record = serde_json::to_string(memory).expect("memory serializes");
    store
        .execute(
            "INSERT INTO memory (id, scope_id, status, kind, trust, fingerprint, schema_version,
                                 body_bytes, created, updated, record)
             VALUES (?1, ?2, ?3, 'observation', 'assertion', ?1, 1, 10, 2, 2, ?4)",
            vec![
                Value::from(memory.id.to_string()),
                Value::from(SCOPE),
                Value::from(memory.status.label()),
                Value::from(record),
            ],
        )
        .await
        .expect("memory inserts");
    // Capture maintains the scope counter in the same transaction (012 B-6);
    // the live total the report reads comes from it.
    store
        .execute(
            "INSERT INTO scope_counter (scope_id, kind, status, count)
             VALUES (?1, 'observation', ?2, 1)
             ON CONFLICT (scope_id, kind, status) DO UPDATE SET count = count + 1",
            vec![Value::from(SCOPE), Value::from(memory.status.label())],
        )
        .await
        .expect("counter increments");
}

async fn activate(store: &StoreHandle, model: &ModelRevision) {
    let mut txn = TxnBuilder::new();
    ModelRegistry::activate(&mut txn, model).expect("active model accepted");
    store
        .txn(txn.into_statements())
        .await
        .expect("model activates");
}

async fn stage(store: &StoreHandle, id: MemoryId, model: &ModelRevision) {
    let mut txn = TxnBuilder::new();
    stage_embedding(&mut txn, SCOPE, id, model, UnixSeconds::new(2)).expect("work stages");
    store
        .txn(txn.into_statements())
        .await
        .expect("work commits");
}

/// Claim one staged job and exhaust its single attempt: a dead letter.
async fn dead_letter_one(store: &StoreHandle, model: &ModelRevision) {
    fail_one(store, model, "provider_error", 1).await;
}

/// Claim the next job and put it back under `class`.
async fn fail_one(store: &StoreHandle, model: &ModelRevision, class: &str, max_attempts: u32) {
    let processor = aicortex_embed::embedding_processor(model.revision);
    let claims = Work::next(
        store,
        aicortex_embed::EMBEDDING_NAMESPACE,
        &processor,
        "test-holder",
        Duration::from_secs(60),
        UnixSeconds::new(3),
        1,
    )
    .await
    .expect("work claims");
    let claim = claims.first().expect("one staged job");
    let mut txn = TxnBuilder::new();
    Work::fail(
        &mut txn,
        claim,
        &FailureDetail {
            class: class.to_owned(),
            detail: None,
        },
        &RetryPolicy {
            max_attempts,
            base: Duration::from_secs(1),
            cap: Duration::from_secs(1),
        },
        UnixSeconds::new(3),
    )
    .expect("failure stages");
    store
        .txn(txn.into_statements())
        .await
        .expect("failure commits");
}

async fn verdict(
    env: &BTreeMap<String, String>,
    manifest: &Manifest,
    store: &StoreHandle,
) -> rahi_cli::AppVerdict {
    embedding_preflight::verdict(
        env,
        manifest,
        store,
        UnixSeconds::new(10),
        Duration::from_secs(5),
    )
    .await
}

#[derive(Deserialize)]
struct CountRow {
    count: i64,
}

async fn count(store: &StoreHandle, sql: &'static str) -> i64 {
    let rows: Vec<CountRow> = store.query_consistent(sql, vec![]).await.expect("count");
    rows.first().map_or(0, |row| row.count)
}

/// A stop signal the test controls.
fn stop_signal() -> (
    watch::Sender<bool>,
    impl Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
    + Clone
    + Send
    + Sync
    + 'static,
) {
    let (sender, receiver) = watch::channel(false);
    let stop = move || {
        let mut receiver = receiver.clone();
        Box::pin(async move {
            let _ = receiver.wait_for(|stopped| *stopped).await;
        }) as std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
    };
    (sender, stop)
}

async fn eventually<F, Fut>(what: &str, mut condition: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = Instant::now() + Duration::from_secs(40);
    while !condition().await {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[test]
fn the_cell_declares_exactly_its_own_checks() {
    let checks = Aicortex::preflight_checks();
    let names: Vec<&str> = checks.iter().map(rahi_cli::AppCheck::name).collect();
    assert_eq!(
        names,
        vec![
            "embedding",
            "graph",
            "decision_outbox",
            "notifications",
            "ingest",
            "credentials",
            "egress"
        ]
    );
}

/// FR-005 through the check: a remote provider whose host the ceiling does
/// not admit fails with the named capability error, and adding the host to
/// the ceiling clears that failure.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr005_a_remote_host_absent_from_the_ceiling_fails_the_check_by_name() {
    let fixture = Fixture::migrated().await;
    let store = fixture.handle();
    let env = remote_env("https://models.example/v1/embed");

    let denied = verdict(&env, &shipped_manifest(), &store).await;
    assert_eq!(denied.outcome, AppOutcome::Fail, "{denied:?}");
    assert!(
        denied.detail.contains("embedding.remote.egress"),
        "{denied:?}"
    );
    assert!(denied.detail.contains("models.example"), "{denied:?}");

    let other = verdict(&env, &granting_manifest("other.example"), &store).await;
    assert_eq!(other.outcome, AppOutcome::Fail, "{other:?}");

    let admitted = verdict(&env, &granting_manifest("models.example"), &store).await;
    assert_ne!(admitted.outcome, AppOutcome::Fail, "{admitted:?}");
    fixture.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_malformed_configuration_fails_the_check_naming_the_variable() {
    let fixture = Fixture::migrated().await;
    let mut env = remote_env("https://models.example/v1/embed");
    env.remove("AICORTEX_EMBED_MODEL");
    let failed = verdict(&env, &shipped_manifest(), &fixture.handle()).await;
    assert_eq!(failed.outcome, AppOutcome::Fail);
    assert!(failed.detail.contains("AICORTEX_EMBED_MODEL"), "{failed:?}");
    fixture.shutdown().await;
}

/// AC-2 on a fresh deployment: nothing configured, nothing active, nothing
/// queued, and the report says so rather than printing nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ac2_a_fresh_deployment_reports_no_model_and_an_empty_queue() {
    let fixture = Fixture::migrated().await;
    let result = verdict(&no_env(), &shipped_manifest(), &fixture.handle()).await;
    assert_eq!(result.outcome, AppOutcome::Pass, "{result:?}");
    for line in [
        "provider: off (captures stage no embedding work)",
        "active model: none",
        "queue: pending=0 dead=0 quarantined=0 held=0 oldest_pending_seconds=none",
        "coverage: no model revision recorded",
        "scopes read: 0",
    ] {
        assert!(
            result.report.iter().any(|l| l == line),
            "{line}: {result:?}"
        );
    }
    fixture.shutdown().await;
}

/// AC-2 with a model and queued work, and FR-003 through the check: a dead
/// letter turns the verdict into a warning that counts it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ac2_fr003_the_report_names_the_model_the_queue_and_warns_on_a_dead_letter() {
    let fixture = Fixture::migrated().await;
    let store = fixture.handle();
    insert_scope(&store).await;
    let model = test_model();
    activate(&store, &model).await;
    let live = memory("Alice keeps a live memory.");
    insert_memory(&store, &live).await;
    stage(&store, MemoryId::now_v7(), &model).await;

    let pending = verdict(&no_env(), &shipped_manifest(), &store).await;
    assert_eq!(pending.outcome, AppOutcome::Warn, "{pending:?}");
    for line in [
        "active model: test-model@1 dims=2 normalized=true",
        "queue: pending=1 dead=0 quarantined=0 held=0 oldest_pending_seconds=8",
        "scopes read: 1",
    ] {
        assert!(
            pending.report.iter().any(|l| l == line),
            "{line}: {pending:?}"
        );
    }
    // The warning here is incomplete coverage, not a dead letter.
    assert!(
        !pending.detail.contains("dead embedding work item"),
        "{pending:?}"
    );

    dead_letter_one(&store, &model).await;
    let dead = verdict(&no_env(), &shipped_manifest(), &store).await;
    assert_eq!(dead.outcome, AppOutcome::Warn, "{dead:?}");
    assert!(
        dead.detail.contains("1 dead embedding work item(s)"),
        "{dead:?}"
    );
    assert!(
        dead.report
            .iter()
            .any(|l| l.starts_with("queue: pending=0 dead=1 ")),
        "{dead:?}"
    );
    assert!(
        dead.report.iter().any(|l| l == "coverage revision 1: 0/1"),
        "{dead:?}"
    );
    fixture.shutdown().await;
}

/// A time budget that has already elapsed stops the walk and says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_exhausted_budget_is_reported_as_a_partial_figure() {
    let fixture = Fixture::migrated().await;
    let store = fixture.handle();
    insert_scope(&store).await;
    let partial = embedding_preflight::verdict(
        &no_env(),
        &shipped_manifest(),
        &store,
        UnixSeconds::new(10),
        Duration::ZERO,
    )
    .await;
    assert_eq!(partial.outcome, AppOutcome::Warn, "{partial:?}");
    assert!(
        partial
            .report
            .iter()
            .any(|l| l.contains("time budget reached")),
        "{partial:?}"
    );
    fixture.shutdown().await;
}

/// Local artifacts that are absent are reported, not hidden: no fetch
/// transport is linked, so an operator must supply them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn absent_local_artifacts_are_a_warning() {
    let fixture = Fixture::migrated().await;
    let models = fixture.models_dir();
    let env = local_env(&models);
    std::fs::remove_file(models.join("model.safetensors")).expect("remove weights");
    // The weights host is absent from the shipped ceiling, so the check
    // refuses first (B-5): the fetch would need egress.
    let refused = verdict(&env, &shipped_manifest(), &fixture.handle()).await;
    assert_eq!(refused.outcome, AppOutcome::Fail, "{refused:?}");
    assert!(
        refused.detail.contains("embedding.weights.egress"),
        "{refused:?}"
    );
    let warned = verdict(
        &env,
        &granting_manifest("models.example"),
        &fixture.handle(),
    )
    .await;
    assert_eq!(warned.outcome, AppOutcome::Warn, "{warned:?}");
    assert!(
        warned
            .report
            .iter()
            .any(|l| l.starts_with("artifact absent:") && l.contains("`serve` fetches it")),
        "{warned:?}"
    );
    fixture.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn services_are_the_collector_alone_when_no_provider_is_configured() {
    let fixture = Fixture::migrated().await;
    let (_sender, stop) = stop_signal();
    let services = embedding_service::build(
        EmbeddingConfig::Disabled,
        fixture.handle(),
        Gauges::new().expect("gauges"),
        None,
        stop,
    );
    let names: Vec<&str> = services
        .iter()
        .map(rahi_cli::ManagedService::name)
        .collect();
    assert_eq!(names, vec![METRICS_NAME]);
    fixture.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn services_include_the_named_worker_when_a_provider_is_configured() {
    let fixture = Fixture::migrated().await;
    let env = local_env(&fixture.models_dir());
    let config = EmbeddingConfig::from_env(&env).expect("configuration parses");
    let (_sender, stop) = stop_signal();
    let services = embedding_service::build(
        config,
        fixture.handle(),
        Gauges::new().expect("gauges"),
        None,
        stop,
    );
    let names: Vec<&str> = services
        .iter()
        .map(rahi_cli::ManagedService::name)
        .collect();
    assert_eq!(names, vec![METRICS_NAME, WORKER_NAME]);
    fixture.shutdown().await;
}

/// B-2 end to end: a worker started before any model is active binds once
/// one is, embeds a staged memory, and returns `Ok` only when told to stop.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn b2_the_worker_binds_after_activation_embeds_and_stops_on_shutdown() {
    let fixture = Fixture::migrated().await;
    let store = fixture.handle();
    let env = local_env(&fixture.models_dir());
    let config = EmbeddingConfig::from_env(&env).expect("configuration parses");
    let (sender, stop) = stop_signal();

    let running = tokio::spawn(embedding_service::work(
        config.clone(),
        store.clone(),
        None,
        stop,
    ));
    // The worker activates the model (B-11) and idles: it neither returns nor
    // fails. The operator's activation then finds the model active.
    eventually("the first activation", || {
        let store = store.clone();
        async move { ModelRegistry::active(&store).await.unwrap().is_some() }
    })
    .await;
    assert!(
        !running.is_finished(),
        "the worker returned before shutdown"
    );

    insert_scope(&store).await;
    let live = memory("red green red");
    insert_memory(&store, &live).await;
    let activation = operator::activate_configured(
        &config,
        &shipped_manifest(),
        None,
        &Sub::new("test-operator"),
        NoTransport,
        &store,
        UnixSeconds::new(5),
    )
    .await
    .expect("the configured model activates");
    assert_eq!((activation.model.revision, activation.changed), (1, false));
    let model = ModelRegistry::active(&store)
        .await
        .expect("registry reads")
        .expect("a model is active");
    stage(&store, live.id, &model).await;

    eventually("the staged memory to be embedded", || {
        let store = store.clone();
        async move { count(&store, "SELECT COUNT(*) AS count FROM embedding").await == 1 }
    })
    .await;
    assert!(
        !running.is_finished(),
        "the worker returned before shutdown"
    );

    sender.send_replace(true);
    let outcome = tokio::time::timeout(Duration::from_secs(20), running)
        .await
        .expect("the worker stops on shutdown")
        .expect("the worker does not panic");
    assert!(outcome.is_ok(), "{outcome:?}");
    fixture.shutdown().await;
}

/// What the outbox holds of first activations.
async fn first_activations(store: &StoreHandle) -> Vec<serde_json::Value> {
    #[derive(serde::Deserialize)]
    struct Row {
        decision: String,
    }
    let rows: Vec<Row> = store
        .query_consistent(
            "SELECT decision FROM decision_outbox
             WHERE json_extract(decision, '$.kind') = 'embedding.first_activation'",
            vec![],
        )
        .await
        .expect("the outbox reads");
    rows.iter()
        .map(|row| serde_json::from_str(&row.decision).expect("a Decision"))
        .collect()
}

/// B-11: where no model ever was, the worker activates the configured one by
/// itself, also beside memories stored before. They keep waiting for a
/// re-embedding pass; what is staged from then on is embedded.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn b11_the_worker_activates_the_first_local_model_once() {
    let fixture = Fixture::migrated().await;
    let store = fixture.handle();
    let env = local_env(&fixture.models_dir());
    let config = EmbeddingConfig::from_env(&env).expect("configuration parses");
    insert_scope(&store).await;
    insert_memory(&store, &memory("green green")).await;

    let (sender, stop) = stop_signal();
    let running = tokio::spawn(embedding_service::work(
        config.clone(),
        store.clone(),
        None,
        stop,
    ));
    eventually("the first activation", || {
        let store = store.clone();
        async move { ModelRegistry::active(&store).await.unwrap().is_some() }
    })
    .await;
    let model = ModelRegistry::active(&store).await.unwrap().unwrap();
    assert_eq!(
        (model.revision, model.model_id.as_str()),
        (1, "static-fixture")
    );

    let recorded = first_activations(&store).await;
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    let decision = recorded.first().unwrap();
    assert_eq!(decision["actor"], "aicortex-serve");
    assert_eq!(
        decision["payload"],
        serde_json::json!({
            "model_id": "static-fixture",
            "revision": 1,
            "dims": 2,
            "normalized": true,
            "weights_sha256": sha(&weights()),
            "tokenizer_sha256": sha(TOKENIZER.as_bytes()),
        })
    );

    let later = memory("red green red");
    insert_memory(&store, &later).await;
    stage(&store, later.id, &model).await;
    eventually("the later memory's embedding", || {
        let store = store.clone();
        async move { count(&store, "SELECT COUNT(*) AS count FROM embedding").await == 1 }
    })
    .await;
    sender.send_replace(true);
    let outcome = tokio::time::timeout(Duration::from_secs(20), running)
        .await
        .expect("the worker stops")
        .expect("no panic");
    assert!(outcome.is_ok(), "{outcome:?}");

    // A later start finds a revision and changes nothing.
    let actor = Sub::new("aicortex-serve");
    let again = activate_first(&config, &store, &actor, UnixSeconds::new(9)).await;
    assert_eq!(again.unwrap(), None);
    assert_eq!(first_activations(&store).await.len(), 1);
    fixture.shutdown().await;
}

/// B-11: of two nodes that start together one activates, whether they name the
/// same model or not, and one Decision says which.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn b11_two_nodes_activate_one_model() {
    for other in ["one", "two"] {
        let fixture = Fixture::migrated().await;
        let store = fixture.handle();
        let actor = Sub::new("aicortex-serve");
        let named = |model: &str| FirstModel {
            model_id: model.to_owned(),
            dims: 2,
            normalized: true,
            weights_sha256: "w".to_owned(),
            tokenizer_sha256: "t".to_owned(),
        };
        let (left, right) = (named("one"), named(other));
        let now = UnixSeconds::new(5);
        let (left, right) = tokio::join!(
            activate_first_model(&store, &left, &actor, now),
            activate_first_model(&store, &right, &actor, now),
        );
        assert_ne!(left.unwrap(), right.unwrap(), "exactly one activates");
        let model = ModelRegistry::active(&store).await.unwrap().unwrap();
        assert_eq!(
            ModelRegistry::latest_revision(&store).await.unwrap(),
            Some(1)
        );
        let recorded = first_activations(&store).await;
        assert_eq!(recorded.len(), 1, "{recorded:?}");
        let said = &recorded.first().unwrap()["payload"]["model_id"];
        assert_eq!(said, model.model_id.as_str());
        fixture.shutdown().await;
    }
}

/// B-11: a store that ever had a revision keeps its state, and neither a remote
/// model nor a file that fails its pin is activated.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b11_nothing_else_is_activated() {
    let fixture = Fixture::migrated().await;
    let store = fixture.handle();
    let actor = Sub::new("aicortex-serve");
    let now = UnixSeconds::new(5);
    let env = local_env(&fixture.models_dir());

    let remote = EmbeddingConfig::from_env(&remote_env("https://models.example")).unwrap();
    let outcome = activate_first(&remote, &store, &actor, now).await;
    assert_eq!(outcome.unwrap(), None);

    let mut wrong = env.clone();
    wrong.insert("AICORTEX_EMBED_WEIGHTS_SHA256".to_owned(), sha(b"another"));
    let wrong = EmbeddingConfig::from_env(&wrong).unwrap();
    assert!(activate_first(&wrong, &store, &actor, now).await.is_err());
    assert_eq!(ModelRegistry::latest_revision(&store).await.unwrap(), None);

    let retired = "INSERT INTO embedding_model
        (model_id, revision, dims, normalized, first_seen, active)
        VALUES ('retired', 4, 2, 1, 1, 0)";
    let retired = rahi_store::Statement::with_params(retired, vec![]);
    store.txn(vec![retired]).await.unwrap();
    let config = EmbeddingConfig::from_env(&env).unwrap();
    let outcome = activate_first(&config, &store, &actor, now).await;
    assert_eq!(outcome.unwrap(), None);
    let first = FirstModel {
        model_id: "static-fixture".to_owned(),
        dims: 2,
        normalized: true,
        weights_sha256: "w".to_owned(),
        tokenizer_sha256: "t".to_owned(),
    };
    let written = activate_first_model(&store, &first, &actor, now).await;
    assert!(!written.unwrap(), "the write holds to the condition itself");
    assert_eq!(ModelRegistry::active(&store).await.unwrap(), None);
    assert!(first_activations(&store).await.is_empty());
    fixture.shutdown().await;
}

/// D-21, D-29: a model activated later is taken up by the running worker, which
/// binds to it without a restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn d29_the_running_worker_follows_the_active_model() {
    let fixture = Fixture::migrated().await;
    let store = fixture.handle();
    let config =
        EmbeddingConfig::from_env(&local_env(&fixture.models_dir())).expect("configuration");
    insert_scope(&store).await;
    let live = memory("red green red");
    insert_memory(&store, &live).await;
    operator::activate_configured(
        &config,
        &shipped_manifest(),
        None,
        &Sub::new("test-operator"),
        NoTransport,
        &store,
        UnixSeconds::new(5),
    )
    .await
    .expect("the configured model activates");
    let first = ModelRegistry::active(&store).await.unwrap().unwrap();
    stage(&store, live.id, &first).await;

    let (sender, stop) = stop_signal();
    let running = tokio::spawn(embedding_service::work(config, store.clone(), None, stop));
    let embedded = |revision: &'static str| {
        let store = store.clone();
        async move { count(&store, revision).await == 1 }
    };
    let (one, two) = (
        "SELECT COUNT(*) AS count FROM embedding WHERE model_revision = 1",
        "SELECT COUNT(*) AS count FROM embedding WHERE model_revision = 2",
    );
    eventually("the first revision's embedding", || embedded(one)).await;

    let second = ModelRevision {
        revision: 2,
        first_seen: UnixSeconds::new(6),
        ..first
    };
    activate(&store, &second).await;
    stage(&store, live.id, &second).await;
    eventually("the second revision's embedding", || embedded(two)).await;

    sender.send_replace(true);
    let outcome = tokio::time::timeout(Duration::from_secs(20), running)
        .await
        .expect("the worker stops")
        .expect("no panic");
    assert!(outcome.is_ok(), "{outcome:?}");
    fixture.shutdown().await;
}

/// D-28: the figures are those of every scope together, and the age is the
/// oldest of them all.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d28_the_figures_cover_every_scope() {
    let fixture = Fixture::migrated().await;
    let store = fixture.handle();
    let model = test_model();
    activate(&store, &model).await;
    let staged = |scope: &'static str, at: u64| {
        let (store, model) = (store.clone(), model.clone());
        async move {
            let mut txn = TxnBuilder::new();
            stage_embedding(
                &mut txn,
                scope,
                MemoryId::now_v7(),
                &model,
                UnixSeconds::new(at),
            )
            .expect("work stages");
            store.txn(txn.into_statements()).await.expect("commits");
        }
    };
    // In the walk's order the oldest work is neither first nor last.
    let scopes = [("scope-1", 4), ("scope-2", 2), ("scope-3", 3)];
    for (scope, _) in scopes {
        store
            .execute(
                "INSERT INTO scope (scope_id, owner, kind, key, created) VALUES (?1, ?1, 'personal', '', 1)",
                vec![Value::from(scope)],
            )
            .await
            .expect("scope inserts");
        store
            .execute(
                "INSERT INTO scope_counter (scope_id, kind, status, count)
                 VALUES (?1, 'observation', 'active', 5)",
                vec![Value::from(scope)],
            )
            .await
            .expect("counter inserts");
        staged(scope, 1).await;
        dead_letter_one(&store, &model).await;
    }
    for (scope, at) in scopes {
        staged(scope, at).await;
    }
    let health =
        EmbeddingPreflight::read_deployment(&store, UnixSeconds::new(10), Duration::from_secs(20))
            .await
            .expect("a walk");
    assert!(health.complete);
    assert_eq!(health.scopes_read, 3);
    let queue = &health.report.queue;
    assert_eq!((queue.pending, queue.dead, queue.held), (3, 3, 0));
    assert_eq!(queue.oldest_pending_age_seconds, Some(8));
    assert_eq!(health.report.live_memories, 15);

    let gauges = Gauges::new().expect("gauges");
    gauges.record(&health);
    assert_eq!((gauges.pending(), gauges.dead()), (3, 3));
    fixture.shutdown().await;
}

/// B-3: the gauges follow the queue and the collector returns `Ok` on stop.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b3_the_collector_publishes_the_dead_letter_count_and_stops_on_shutdown() {
    let fixture = Fixture::migrated().await;
    let store = fixture.handle();
    insert_scope(&store).await;
    let model = test_model();
    activate(&store, &model).await;
    stage(&store, MemoryId::now_v7(), &model).await;
    dead_letter_one(&store, &model).await;

    let gauges = Gauges::new().expect("gauges");
    let registry = prometheus::Registry::new();
    gauges.register(&registry).expect("gauges register once");
    assert!(gauges.register(&registry).is_err(), "a name registers once");

    let (sender, stop) = stop_signal();
    let running = tokio::spawn(embedding_service::collect(
        store.clone(),
        gauges.clone(),
        stop,
    ));
    eventually("the dead-letter gauge", || {
        let gauges = gauges.clone();
        async move { gauges.dead() == 1 }
    })
    .await;
    assert_eq!(gauges.pending(), 0);
    let exposition: Vec<String> = registry
        .gather()
        .iter()
        .map(|family| family.name().to_owned())
        .collect();
    assert!(
        exposition.contains(&embedding_service::DEAD_LETTERS.to_owned())
            && exposition.contains(&embedding_service::OLDEST_PENDING_AGE.to_owned()),
        "{exposition:?}"
    );

    sender.send_replace(true);
    let outcome = tokio::time::timeout(Duration::from_secs(20), running)
        .await
        .expect("the collector stops on shutdown")
        .expect("the collector does not panic");
    assert!(outcome.is_ok(), "{outcome:?}");
    fixture.shutdown().await;
}

/// D-28: a walk that ran out of time is marked, so its figures are never read
/// as the whole deployment's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d28_the_gauges_say_when_they_are_a_lower_bound() {
    let fixture = Fixture::migrated().await;
    let store = fixture.handle();
    insert_scope(&store).await;
    let gauges = Gauges::new().expect("gauges");
    let registry = prometheus::Registry::new();
    gauges.register(&registry).expect("registers");
    let partial = || {
        let families = registry.gather();
        let family = families
            .iter()
            .find(|family| family.name() == embedding_service::PARTIAL)
            .expect("the gauge is exposed");
        family.get_metric()[0].get_gauge().get_value()
    };
    for (budget, expected) in [(Duration::from_secs(20), 0.0), (Duration::ZERO, 1.0)] {
        let health = EmbeddingPreflight::read_deployment(&store, UnixSeconds::new(5), budget)
            .await
            .expect("a walk");
        assert_eq!(health.complete, expected < 0.5);
        gauges.record(&health);
        assert!((partial() - expected).abs() < 0.1);
    }
    fixture.shutdown().await;
}

/// Work of a pass that waits at its cap is shown as held on every surface, and
/// on none as pending, failed or dead (spec 049 D-17).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spec049_held_work_is_shown_apart_from_failures() {
    let fixture = Fixture::migrated().await;
    let store = fixture.handle();
    insert_scope(&store).await;
    let model = test_model();
    activate(&store, &model).await;
    stage(&store, MemoryId::now_v7(), &model).await;
    fail_one(&store, &model, aicortex_store::CAP_REACHED, u32::MAX).await;

    let verdict = verdict(&no_env(), &shipped_manifest(), &store).await;
    assert_eq!(verdict.outcome, AppOutcome::Pass, "{verdict:?}");
    let line = "queue: pending=0 dead=0 quarantined=0 held=1 oldest_pending_seconds=none";
    assert!(verdict.report.iter().any(|l| l == line), "{verdict:?}");
    assert!(verdict.detail.contains(" held=1 "), "{verdict:?}");

    let gauges = Gauges::new().expect("gauges");
    let (sender, stop) = stop_signal();
    let running = tokio::spawn(embedding_service::collect(
        store.clone(),
        gauges.clone(),
        stop,
    ));
    eventually("the held gauge", || {
        let gauges = gauges.clone();
        async move { gauges.held() == 1 }
    })
    .await;
    assert_eq!((gauges.pending(), gauges.dead()), (0, 0));
    sender.send_replace(true);
    running.await.expect("joins").expect("collects");

    let origin = operator_surface(&store, &no_env()).await;
    let answer = reqwest::get(format!("{origin}/embedding/status?scope_id={SCOPE}"))
        .await
        .expect("the route answers");
    let body = answer.text().await.expect("a body");
    let body: serde_json::Value = serde_json::from_str(&body).expect("a JSON body");
    assert_eq!(body["queue"]["held"], 1);
    for other in ["pending", "dead", "quarantined"] {
        assert_eq!(body["queue"][other], 0, "{other}");
    }
    assert!(body["queue"]["oldest_pending_age_seconds"].is_null());
    fixture.shutdown().await;
}

/// Serve the operator routes over `env` and return their address.
async fn operator_surface(store: &StoreHandle, env: &BTreeMap<String, String>) -> String {
    let manifest = shipped_manifest();
    let ledger = Ledger::open(
        store.clone(),
        LedgerSigner::from_seed([31; 32]),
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
    let state = AppState::new(kernel, store.clone(), ledger, config);
    // The chassis leaves the principal here, behind its operator gate.
    let operator = Principal {
        sub: Sub::new("operator-1"),
        email: None,
        email_verified: false,
        roles: std::collections::BTreeSet::new(),
        issued_at: UnixSeconds::new(1),
    };
    let router = aicortex::operator_router(state, env).layer(axum::Extension(operator));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a loopback port");
    let origin = format!("http://{}", listener.local_addr().expect("its address"));
    tokio::spawn(async move { axum::serve(listener, router).await });
    origin
}

async fn reembed(origin: &str, body: serde_json::Value) -> (u16, serde_json::Value) {
    post(origin, "embedding/reembed", body).await
}

async fn post(origin: &str, path: &str, body: serde_json::Value) -> (u16, serde_json::Value) {
    let response = reqwest::Client::default()
        .post(format!("{origin}/{path}"))
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .expect("the route answers");
    let status = response.status().as_u16();
    let text = response.text().await.expect("a body");
    (status, serde_json::from_str(&text).expect("a JSON body"))
}

/// Spec 049 B-2, B-3: a dry run reports and stages nothing, for a remote and
/// a local provider, and a request without it stages as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spec049_b2_the_reembed_route_previews_and_stages_only_without_dry_run() {
    let fixture = Fixture::migrated().await;
    let store = fixture.handle();
    insert_scope(&store).await;
    insert_memory(&store, &memory("red green")).await;
    let mut priced = remote_env("https://models.example/embed");
    for (key, value) in [
        ("AICORTEX_EMBED_BYTES_PER_TOKEN", "4"),
        ("AICORTEX_EMBED_PRICE_MICROS_PER_MILLION_TOKENS", "2000000"),
        ("AICORTEX_EMBED_PRICE_CURRENCY", "USD"),
    ] {
        priced.insert(key.to_owned(), value.to_owned());
    }
    let unpriced = remote_env("https://models.example/embed");
    let local = local_env(&fixture.models_dir());
    let work = "SELECT COUNT(*) AS count FROM rahi_processing";
    let dry = serde_json::json!({ "scope_id": SCOPE, "dry_run": true });

    let mut model = test_model();
    model.model_id = ModelId::new("remote-model").expect("model id");
    model.dims = 8;
    activate(&store, &model).await;
    let origin = operator_surface(&store, &priced).await;
    let (status, body) = reembed(&origin, dry.clone()).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body,
        serde_json::json!({
            "dry_run": true,
            "scope_id": SCOPE,
            "target": { "model_id": "remote-model", "revision": 1 },
            "memories": 1,
            "refused_memories": 0,
            "chunks": 1,
            "embedded_chunks": 0,
            "chunks_to_embed": 1,
            "estimated_input_tokens": 3,
            "pricing": "declared",
            "pricing_unknown_reason": null,
            "estimated_cost_micros": 6,
            "currency": "USD",
            "exposure": body["exposure"],
        })
    );
    let exposure = body["exposure"].as_str().expect("it is stated");
    assert!(exposure.contains("can pass it"), "{exposure}");
    let (status, body) = reembed(
        &origin,
        serde_json::json!({ "scope_id": SCOPE, "dry_run": true, "limit": 1 }),
    )
    .await;
    assert!((400..500).contains(&status), "{status}: {body}");

    let unknown = operator_surface(&store, &unpriced).await;
    let (status, body) = reembed(&unknown, dry.clone()).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["pricing"], "pricing unknown");
    assert!(body["estimated_cost_micros"].is_null(), "{body}");
    assert_eq!(count(&store, work).await, 0, "a dry run enqueued work");

    // A remote pass is refused without a cap (049 B-4).
    let (status, body) = reembed(&origin, serde_json::json!({ "scope_id": SCOPE })).await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(count(&store, work).await, 0);

    model.model_id = ModelId::new("static-fixture").expect("model id");
    model.dims = 2;
    model.revision = 2;
    activate(&store, &model).await;
    let origin = operator_surface(&store, &local).await;
    let (status, body) = reembed(&origin, dry).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["pricing"], "local");
    assert_eq!(body["estimated_cost_micros"], 0);
    assert_eq!(body["estimated_input_tokens"], 2);
    assert_eq!(count(&store, work).await, 0, "a dry run enqueued work");
    let (status, body) = reembed(
        &origin,
        serde_json::json!({ "scope_id": SCOPE, "dry_run": false }),
    )
    .await;
    assert_eq!((status, &body["staged"]), (200, &serde_json::json!(1)));
    fixture.shutdown().await;
}

/// Spec 049 B-4, B-6, B-7: the route records who approved the cap, the status
/// shows the amounts of the scope, and preflight shows totals and no scope.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spec049_b7_a_cap_is_approved_by_the_operator_and_its_amounts_are_shown() {
    let fixture = Fixture::migrated().await;
    let store = fixture.handle();
    let scope = aicortex_store::ScopeId::of(&Scope::personal(Sub::new("alice")));
    store
        .execute(
            "INSERT INTO scope (scope_id, owner, kind, key, created)
             VALUES (?1, 'alice', 'personal', '', 1)",
            vec![Value::from(scope.as_str())],
        )
        .await
        .expect("scope inserts");
    let mut model = test_model();
    model.model_id = ModelId::new("remote-model").expect("model id");
    model.dims = 8;
    activate(&store, &model).await;
    let mut env = remote_env("https://models.example/embed");
    for (key, value) in [
        ("AICORTEX_EMBED_BYTES_PER_TOKEN", "4"),
        ("AICORTEX_EMBED_PRICE_MICROS_PER_MILLION_TOKENS", "2000000"),
        ("AICORTEX_EMBED_PRICE_CURRENCY", "USD"),
        (
            "AICORTEX_EMBED_MAX_PRICE_MICROS_PER_MILLION_TOKENS",
            "2000000",
        ),
        ("AICORTEX_EMBED_REQUEST_OVERHEAD_TOKENS", "0"),
    ] {
        env.insert(key.to_owned(), value.to_owned());
    }
    let origin = operator_surface(&store, &env).await;
    let ask = |extra: serde_json::Value| {
        let mut body = serde_json::json!({ "scope_id": scope.as_str() });
        for (key, value) in extra.as_object().expect("an object") {
            body[key] = value.clone();
        }
        reembed_raw(&origin, body)
    };
    for refused in [
        serde_json::json!({ "cost_cap_micros": 500 }),
        serde_json::json!({ "currency": "USD" }),
        serde_json::json!({ "cost_cap_micros": 0, "currency": "USD" }),
        serde_json::json!({ "cost_cap_micros": -1, "currency": "USD" }),
        serde_json::json!({ "cost_cap_micros": 1.5, "currency": "USD" }),
        serde_json::json!({ "cost_cap_micros": 5, "currency": "USD", "dry_run": true }),
    ] {
        let status = ask(refused.clone()).await;
        assert!((400..500).contains(&status), "{refused}: {status}");
    }
    let staged = "SELECT COUNT(*) AS count FROM decision_outbox
                  WHERE json_extract(decision, '$.actor') = 'operator-1'";
    assert_eq!(count(&store, staged).await, 0);
    let approved = serde_json::json!({ "cost_cap_micros": 500, "currency": "USD" });
    assert_eq!(ask(approved.clone()).await, 200);
    assert_eq!(count(&store, staged).await, 1);
    assert_eq!(ask(approved).await, 409);
    assert_eq!(count(&store, staged).await, 1);

    let shown = async || {
        let answer = reqwest::get(format!(
            "{origin}/embedding/status?scope_id={}",
            scope.as_str()
        ))
        .await
        .expect("the route answers");
        let body = answer.text().await.expect("a body");
        serde_json::from_str::<serde_json::Value>(&body).expect("a JSON body")
    };
    let body = shown().await;
    let pass = &body["remote_passes"][0];
    for (key, value) in [
        ("authorized_micros", serde_json::json!(500)),
        ("spent_micros", serde_json::json!(0)),
        ("remaining_micros", serde_json::json!(500)),
        ("paused", serde_json::json!(false)),
        ("state", serde_json::json!("open")),
    ] {
        assert_eq!(pass[key], value, "{key}: {body}");
    }
    assert!(pass["exposure"].is_string(), "{body}");

    let verdict = verdict(&no_env(), &shipped_manifest(), &store).await;
    let line = "re-embedding spend: currency=USD passes=1 paused=0 authorized_micros=500 \
                spent_micros=0 remaining_micros=500";
    assert!(verdict.report.iter().any(|l| l == line), "{verdict:?}");
    assert!(
        !format!("{verdict:?}").contains(scope.as_str()),
        "{verdict:?}"
    );

    // A batch that does not fit pauses the pass, and both say so.
    let debit = aicortex_store::BatchDebit {
        scope_id: scope.as_str().to_owned(),
        revision: model.revision,
        batch_id: "too-large".to_owned(),
        ceiling_micros: 501,
        currency: "USD".to_owned(),
    };
    let admission = aicortex_store::EmbeddingSpendRepo::new()
        .admit(&store, &debit, UnixSeconds::new(20))
        .await
        .expect("the admission is judged");
    assert!(
        matches!(admission, aicortex_store::Admission::CapReached(_)),
        "{admission:?}"
    );
    let body = shown().await;
    let pass = &body["remote_passes"][0];
    assert_eq!(
        (&pass["paused"], &pass["state"]),
        (&true.into(), &"cap_reached".into()),
        "{body}"
    );
    let verdict = self::verdict(&no_env(), &shipped_manifest(), &store).await;
    assert!(
        verdict
            .report
            .iter()
            .any(|line| line.contains("passes=1 paused=1")),
        "{verdict:?}"
    );
    fixture.shutdown().await;
}

/// The status alone: a body the route cannot parse is refused as plain text.
async fn reembed_raw(origin: &str, body: serde_json::Value) -> u16 {
    reqwest::Client::default()
        .post(format!("{origin}/embedding/reembed"))
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .expect("the route answers")
        .status()
        .as_u16()
}

/// Spec 049 D-23: the provider the cell boots from its configuration says it is
/// billed when it wraps the remote one, priced or not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spec049_b4_the_configured_provider_passes_on_that_it_is_billed() {
    let fixture = Fixture::migrated().await;
    let store = fixture.handle();
    let manifest = granting_manifest("models.example");
    let ledger = Ledger::open(
        store.clone(),
        LedgerSigner::from_seed([31; 32]),
        manifest.hash().expect("manifest hashes"),
    )
    .await
    .expect("ledger opens");
    let kernel = Kernel::boot(manifest, store.clone(), ledger)
        .await
        .expect("kernel boots");
    let egress = Governed::new(
        &kernel,
        aicortex_embed::EMBEDDING_SERVICE,
        rahi_kernel::CapabilityKind::HttpEgress,
        "*",
        Egress,
    )
    .expect("the grant admits it");
    let mut env = remote_env("https://models.example/embed");
    let billing = async |env: &BTreeMap<String, String>| {
        EmbeddingConfig::from_env(env)
            .expect("parses")
            .boot(Some(&egress), &Sub::new("probe"), NoTransport)
            .await
            .expect("boots")
            .expect("a provider is configured")
            .billing()
    };
    assert_eq!(billing(&env).await, Billing::Remote(None));
    for (key, value) in [
        ("AICORTEX_EMBED_BYTES_PER_TOKEN", "4"),
        ("AICORTEX_EMBED_PRICE_MICROS_PER_MILLION_TOKENS", "1"),
        ("AICORTEX_EMBED_PRICE_CURRENCY", "USD"),
        ("AICORTEX_EMBED_MAX_PRICE_MICROS_PER_MILLION_TOKENS", "1"),
        ("AICORTEX_EMBED_REQUEST_OVERHEAD_TOKENS", "0"),
    ] {
        env.insert(key.to_owned(), value.to_owned());
    }
    assert!(matches!(billing(&env).await, Billing::Remote(Some(_))));
    fixture.shutdown().await;
}

/// Spec 014 B-12: the route answers counts alone, changes nothing on a dry
/// run, and records who asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spec014_b12_the_operator_holds_a_scope_to_the_rules_in_force() {
    const ROUTE: &str = "erasure/reconcile";
    let fixture = Fixture::migrated().await;
    let store = fixture.handle();
    insert_scope(&store).await;
    let gone = memory("red green");
    insert_memory(&store, &gone).await;
    store
        .txn(
            [
                "UPDATE memory SET status = 'erased'",
                "INSERT INTO edge (edge_id, scope_id, subject, predicate, object_literal,
                    confidence, extractor, extractor_version, valid_from, status, created)
                 SELECT 'edge-1', scope_id, 'someone', 'says', 'red', 1, 'x', 1, 1, 'active', 1
                 FROM memory",
                "INSERT INTO entity (entity_id, scope_id, kind, canonical, first_seen, last_seen,
                    vector)
                 SELECT 'entity-1', scope_id, 'person', '', 1, 1, x'0000' FROM memory",
            ]
            .map(rahi_store::Statement::new)
            .to_vec(),
        )
        .await
        .expect("the rows commit");
    let origin = operator_surface(&store, &no_env()).await;
    let marked = "SELECT COUNT(*) AS count FROM edge WHERE status = 'origin_erased'";
    let vectors = "SELECT COUNT(*) AS count FROM entity WHERE vector IS NOT NULL";
    let recorded = "SELECT COUNT(*) AS count FROM decision_outbox
        WHERE json_extract(decision, '$.payload.authority') = 'operator-1'
          AND json_extract(decision, '$.payload.reason_code') = 'erasure_reconcile'";

    let dry = serde_json::json!({ "scope_id": SCOPE, "dry_run": true });
    let (status, said) = post(&origin, ROUTE, dry).await;
    assert_eq!(status, 200, "{said}");
    assert_eq!(said["counts"]["edges_marked"], 1);
    assert_eq!(said["counts"]["entity_vectors"], 0);
    assert_eq!(
        (&said["entity_vectors"], &said["remaining"]),
        (&1.into(), &0.into())
    );
    assert_eq!(
        (&said["dry_run"], &said["scope_id"]),
        (&true.into(), &SCOPE.into())
    );
    assert!(said["decision"].is_null());
    assert_eq!(count(&store, marked).await, 0, "a dry run changed a row");
    assert_eq!(count(&store, recorded).await, 0);

    let (status, done) = post(&origin, ROUTE, serde_json::json!({ "scope_id": SCOPE })).await;
    assert_eq!(status, 200, "{done}");
    assert_eq!(done["counts"], said["counts"]);
    assert!(done["decision"].is_string(), "{done}");
    assert_eq!(count(&store, marked).await, 1);
    assert_eq!(count(&store, vectors).await, 1, "it was not asked for");
    assert_eq!(count(&store, recorded).await, 1);
    for private in [gone.id.to_string().as_str(), "red", "edge-1", "entity-1"] {
        assert!(!format!("{said}{done}").contains(private), "{private}");
    }

    let asked = serde_json::json!({ "scope_id": SCOPE, "vectors": true });
    let (status, done) = post(&origin, ROUTE, asked).await;
    assert_eq!(
        (status, &done["counts"]["entity_vectors"]),
        (200, &1.into())
    );
    assert_eq!(count(&store, vectors).await, 0);

    // A scope with nothing left, and one that does not exist, look the same.
    let mut answers = Vec::new();
    for scope in [SCOPE, "nowhere"] {
        let (status, mut body) =
            post(&origin, ROUTE, serde_json::json!({ "scope_id": scope })).await;
        assert_eq!(status, 200, "{body}");
        body["scope_id"] = serde_json::Value::Null;
        answers.push(body);
    }
    assert_eq!(answers[0], answers[1]);
    assert_eq!(count(&store, recorded).await, 2);
    let typo = serde_json::json!({ "scope_id": SCOPE, "dryrun": true });
    let response = reqwest::Client::default()
        .post(format!("{origin}/{ROUTE}"))
        .header("content-type", "application/json")
        .body(typo.to_string())
        .send()
        .await
        .expect("the route answers");
    assert_eq!(
        response.status().as_u16(),
        422,
        "a misspelt switch is no run"
    );
    fixture.shutdown().await;
}
