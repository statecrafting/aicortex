//! The re-embedding dry run (spec 049 B-2, B-3; FR-001, and the preview half
//! of FR-005) and the worker's admission at a cost cap (B-5, B-8; FR-003,
//! FR-004, FR-007, FR-008), against the product's real migrations.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

use std::collections::BTreeMap;
use std::net::{SocketAddr, TcpListener};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aicortex_embed::operator::{CostCap, preview_scope, reembed_scope, request_pass};
use aicortex_embed::{
    BatchPrice, Billing, ChunkConfig, Chunker, CostEstimate, DeclaredPrice, EMBEDDING_NAMESPACE,
    Embedded, EmbeddingConfig, EmbeddingProvider, EmbeddingWorker, ModelId, ModelRegistry,
    QueueHealth, Vector, WorkerConfig, WorkerReport, activate_provider, default_worker_config,
    embedding_processor, preview_reembedding, queue_health, stage_live_embedding,
};
use aicortex_store::{
    Authorized, CAP_REACHED, EmbeddingSpendRepo, NOT_AUTHORIZED, ScopeId, SpendGrant, SpendStatus,
};
use aicortex_types::{
    Actor, ActorId, Importance, Memory, MemoryBody, MemoryId, MemoryKind, MemoryParts, Provenance,
    Scope, SourceRef, SourceSystem, TrustClass,
};
use rahi_store::{
    EncKey, EncKeys, FailureDetail, RetryPolicy, Store, StoreConfig, StoreHandle, StoreSecrets,
    TxnBuilder, Value, Work, coordination_set, receipt_set,
};
use rahi_types::{Error, Sub, UnixSeconds};
use ring::digest::{SHA256, digest};
use serde::Deserialize;

const SCOPE: &str = "scope-a";

/// Three sentences: chunks of 11, 11, and 10 bytes under `chunker`.
const LONG: &str = "aaaa bbbb. cccc dddd. eeee ffff.";
/// One chunk of 9 bytes.
const SHORT: &str = "red green";

/// A remote provider stand-in that records every text it is sent.
#[derive(Clone, Debug, Default)]
struct Recorder {
    calls: Arc<Mutex<Vec<Vec<String>>>>,
}

impl Recorder {
    fn calls(&self) -> Vec<Vec<String>> {
        self.calls.lock().unwrap().clone()
    }
}

impl EmbeddingProvider for Recorder {
    fn id(&self) -> ModelId {
        ModelId::new("remote-model").expect("model id")
    }

    fn dims(&self) -> u16 {
        2
    }

    fn normalized(&self) -> bool {
        true
    }

    async fn embed(&self, batch: &[&str]) -> Result<Vec<Vector>, Error> {
        self.calls
            .lock()
            .unwrap()
            .push(batch.iter().map(|text| (*text).to_owned()).collect());
        batch.iter().map(|_| Vector::new(vec![1.0, 0.0])).collect()
    }

    fn billing(&self) -> Billing {
        Billing::InProcess
    }
}

struct Fixture {
    store: Store,
    directory: tempfile::TempDir,
}

impl Fixture {
    /// A migrated single-voter store. The two setup races of 015 D-34 (a port
    /// taken between probe and bind, a lost first connection) are retried in
    /// a fresh directory on fresh ports, at most five times.
    async fn migrated() -> Self {
        let mut last = None;
        for _ in 0..5 {
            let directory = tempfile::tempdir().expect("temporary directory");
            let store = match Store::open(&store_config(directory.path())).await {
                Ok(store) => store,
                Err(error) if error.message().contains("Address already in use") => {
                    last = Some(error);
                    continue;
                }
                Err(error) => panic!("the store opens: {error}"),
            };
            match migrate(&store.handle()).await {
                Ok(()) => return Self { store, directory },
                Err(error) if error.message().contains("request timed out") => {
                    let _ = store.shutdown().await;
                    last = Some(error);
                }
                Err(error) => panic!("the migrations apply: {error}"),
            }
        }
        panic!("the fixture store is ready: {last:?}")
    }

    fn handle(&self) -> StoreHandle {
        self.store.handle()
    }

    async fn shutdown(self) {
        self.store.shutdown().await.expect("the store stops");
    }
}

async fn migrate(store: &StoreHandle) -> Result<(), Error> {
    store.migrate(aicortex_store::migrations()).await?;
    store
        .migrate_sets(&[], &[coordination_set(), receipt_set()])
        .await?;
    for scope in [SCOPE, "scope-b"] {
        store
            .execute(
                "INSERT INTO scope (scope_id, owner, kind, key, created)
                 VALUES (?1, ?1, 'personal', '', 1)",
                vec![Value::from(scope)],
            )
            .await?;
    }
    Ok(())
}

fn free_addr() -> SocketAddr {
    TcpListener::bind("127.0.0.1:0")
        .expect("free loopback port")
        .local_addr()
        .expect("bound address")
}

fn store_config(directory: &Path) -> StoreConfig {
    StoreConfig {
        node_id: 1,
        nodes: Vec::new(),
        data_dir: directory.join("hiqlite"),
        raft_addr: free_addr(),
        api_addr: free_addr(),
        secrets: StoreSecrets {
            secret_raft: "raft-secret-for-preview-tests".to_owned(),
            secret_api: "api-secret-for-preview-tests".to_owned(),
            enc_keys: EncKeys {
                active: "test".to_owned(),
                keys: vec![EncKey {
                    id: "test".to_owned(),
                    key: vec![29_u8; 32],
                }],
            },
        },
        backup_keep_days: 1,
        s3: None,
    }
}

async fn insert(store: &StoreHandle, scope: &str, status: &str, text: &str) -> MemoryId {
    let at = UnixSeconds::new(2);
    let memory = Memory::new(MemoryParts {
        id: MemoryId::now_v7(),
        scope: Scope::personal(Sub::new(scope)),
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
    });
    store
        .execute(
            "INSERT INTO memory (id, scope_id, status, kind, trust, fingerprint, schema_version,
                                 body_bytes, created, updated, record)
             VALUES (?1, ?2, ?3, 'observation', 'assertion', ?1, 1, 10, 2, 2, ?4)",
            vec![
                Value::from(memory.id.to_string()),
                Value::from(scope),
                Value::from(status),
                Value::from(serde_json::to_string(&memory).expect("memory serializes")),
            ],
        )
        .await
        .expect("memory inserts");
    memory.id
}

#[derive(Debug, Deserialize)]
struct NameRow {
    name: String,
}

#[derive(Debug, Deserialize)]
struct CountRow {
    count: i64,
}

/// The row count of every table in the store.
async fn row_counts(store: &StoreHandle) -> BTreeMap<String, i64> {
    let tables: Vec<NameRow> = store
        .query_consistent(
            "SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name",
            vec![],
        )
        .await
        .expect("tables list");
    let mut counts = BTreeMap::new();
    for NameRow { name } in tables {
        let rows: Vec<CountRow> = store
            .query_consistent(format!("SELECT COUNT(*) AS count FROM \"{name}\""), vec![])
            .await
            .expect("rows count");
        counts.insert(name, rows[0].count);
    }
    for table in ["memory", "embedding", "chunk"] {
        assert!(counts.contains_key(table), "{table} was not counted");
    }
    counts
}

fn chunker() -> Chunker {
    Chunker::new(ChunkConfig {
        threshold_bytes: 16,
        target_bytes: 16,
        overlap_bytes: 0,
        max_chunks_per_memory: 4,
    })
    .expect("chunker")
}

fn env(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

fn remote(extra: &[(&str, &str)]) -> Result<EmbeddingConfig, Error> {
    let mut env = env(&[
        ("AICORTEX_EMBED_PROVIDER", "remote"),
        ("AICORTEX_EMBED_MODEL", "remote-model"),
        ("AICORTEX_EMBED_DIMS", "2"),
        ("AICORTEX_EMBED_ENDPOINT", "https://models.example/embed"),
    ]);
    env.extend(self::env(extra));
    EmbeddingConfig::from_env(&env)
}

const BYTES: (&str, &str) = ("AICORTEX_EMBED_BYTES_PER_TOKEN", "4");
const PRICE: (&str, &str) = ("AICORTEX_EMBED_PRICE_MICROS_PER_MILLION_TOKENS", "2500000");
const CURRENCY: (&str, &str) = ("AICORTEX_EMBED_PRICE_CURRENCY", "USD");
const MAXIMUM: (&str, &str) = (
    "AICORTEX_EMBED_MAX_PRICE_MICROS_PER_MILLION_TOKENS",
    "3000000",
);
const OVERHEAD: (&str, &str) = ("AICORTEX_EMBED_REQUEST_OVERHEAD_TOKENS", "7");

/// Run the real pass: stage the scope, then drain it into `provider`.
async fn run_pass(store: &StoreHandle, provider: &Recorder) {
    reembed_scope(store, SCOPE, None, 100, UnixSeconds::new(10))
        .await
        .expect("the pass stages");
    let model = ModelRegistry::active(store)
        .await
        .expect("registry reads")
        .expect("a model is active");
    let worker = EmbeddingWorker::new(
        provider.clone(),
        model,
        chunker(),
        default_worker_config(),
        "preview-tests",
    )
    .expect("worker");
    while worker
        .drain(store, UnixSeconds::new(11))
        .await
        .expect("drains")
        .claimed
        > 0
    {}
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr001_a_dry_run_reports_counts_and_cost_and_calls_and_writes_nothing() {
    let fixture = Fixture::migrated().await;
    let store = fixture.handle();
    let provider = Recorder::default();
    let config = remote(&[BYTES, PRICE, CURRENCY]).expect("configuration parses");
    let refused = preview_scope(&store, &config, &chunker(), SCOPE)
        .await
        .expect_err("no revision is active");
    assert!(matches!(refused, Error::Conflict(_)), "{refused}");
    activate_provider(&store, &provider, UnixSeconds::new(3))
        .await
        .expect("the remote model activates");

    // One memory of three chunks is already embedded under the target.
    insert(&store, SCOPE, "active", LONG).await;
    run_pass(&store, &provider).await;
    let before_calls = provider.calls();
    assert_eq!(before_calls.len(), 1, "the recorder sees real calls");

    // Two to embed; two the worker would refuse, one for its chunk count and
    // one for having no text; the rest are not the pass's to embed.
    insert(&store, SCOPE, "active", LONG).await;
    insert(&store, SCOPE, "active", SHORT).await;
    insert(&store, SCOPE, "active", &LONG.repeat(4)).await;
    insert(&store, SCOPE, "active", "").await;
    insert(&store, SCOPE, "erased", SHORT).await;
    insert(&store, SCOPE, "quarantined", SHORT).await;
    insert(&store, "scope-b", "active", SHORT).await;

    let before_rows = row_counts(&store).await;
    let preview = preview_scope(&store, &config, &chunker(), SCOPE)
        .await
        .expect("previews");
    assert_eq!(
        provider.calls(),
        before_calls,
        "a dry run called a provider"
    );
    assert_eq!(row_counts(&store).await, before_rows, "a dry run wrote");

    assert_eq!(preview.scope_id, SCOPE);
    assert_eq!(preview.target.revision, 1);
    assert_eq!(preview.memories, 5);
    assert_eq!(preview.refused_memories, 2);
    assert_eq!(preview.embedded_chunks, 3);
    assert_eq!(preview.chunks_to_embed, 4);
    assert_eq!(preview.chunks, 7);
    // 11, 11, 10, and 9 bytes at four bytes a token, rounded up per chunk.
    assert_eq!(preview.input_tokens, Some(12));
    // Twelve tokens at 2.50 per million are thirty micro-units.
    assert_eq!(
        preview.cost,
        CostEstimate::Declared {
            micros: 30,
            currency: "USD".to_owned()
        }
    );

    // The real pass sends exactly the chunks the preview counted.
    run_pass(&store, &provider).await;
    let sent: Vec<String> = provider.calls()[before_calls.len()..].concat();
    assert_eq!(sent.len(), 4);
    let tokens: usize = sent.iter().map(|text| text.len().div_ceil(4)).sum();
    assert_eq!(tokens, 12);
    let after = preview_scope(&store, &config, &chunker(), SCOPE)
        .await
        .expect("previews again");
    assert_eq!((after.embedded_chunks, after.chunks_to_embed), (7, 0));
    assert!(matches!(
        after.cost,
        CostEstimate::Declared { micros: 0, .. }
    ));
    fixture.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b2_pricing_is_unknown_unless_price_and_counting_are_declared_for_the_active_model() {
    let fixture = Fixture::migrated().await;
    let store = fixture.handle();
    activate_provider(&store, &Recorder::default(), UnixSeconds::new(3))
        .await
        .expect("activates");
    // More than one store page, so the walk is exercised across pages.
    for _ in 0..51 {
        insert(&store, SCOPE, "active", SHORT).await;
    }
    let other = remote(&[
        BYTES,
        PRICE,
        CURRENCY,
        ("AICORTEX_EMBED_MODEL", "another-model"),
    ]);
    for (config, tokens, names) in [
        (remote(&[]), None, "PRICE_MICROS_PER_MILLION_TOKENS"),
        (
            remote(&[BYTES]),
            Some(153),
            "PRICE_MICROS_PER_MILLION_TOKENS",
        ),
        (remote(&[PRICE, CURRENCY]), None, "BYTES_PER_TOKEN"),
        (other, None, "does not serve the active model"),
        (
            Ok(EmbeddingConfig::Disabled),
            None,
            "does not serve the active model",
        ),
    ] {
        let config = config.expect("configuration parses");
        let preview = preview_scope(&store, &config, &chunker(), SCOPE)
            .await
            .expect("previews");
        assert_eq!(preview.chunks_to_embed, 51, "counts do not need a price");
        assert_eq!(preview.input_tokens, tokens);
        let CostEstimate::Unknown { reason } = preview.cost else {
            panic!("{:?} is a guess", preview.cost);
        };
        assert!(reason.contains(names), "{reason}");
    }

    let mut inactive = ModelRegistry::active(&store)
        .await
        .expect("registry reads")
        .expect("active");
    inactive.active = false;
    let refused = preview_reembedding(
        &store,
        &EmbeddingConfig::Disabled,
        &chunker(),
        SCOPE,
        &inactive,
    )
    .await
    .expect_err("an inactive revision has no pass to preview");
    assert!(matches!(refused, Error::Validation(_)), "{refused}");
    fixture.shutdown().await;
}

/// B-3 and the preview half of FR-005: zero cost, with no cap and no price.
/// The pass itself is 015's `activation_reembedding_and_drop_form_one_migration`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr005_a_local_preview_costs_nothing_and_needs_no_price() {
    const TOKENIZER: &str = r#"{
      "normalizer": {"type": "BertNormalizer", "lowercase": true},
      "pre_tokenizer": {"type": "BertPreTokenizer"},
      "model": {"type": "WordPiece", "unk_token": "[UNK]",
                "vocab": {"[UNK]": 0, "red": 1, "green": 2}}
    }"#;
    let sha: String = digest(&SHA256, TOKENIZER.as_bytes())
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let fixture = Fixture::migrated().await;
    let store = fixture.handle();
    let models = fixture.directory.path().join("models");
    std::fs::create_dir_all(&models).expect("models directory");
    // The stand-in's identity, configured as a local model.
    let config = EmbeddingConfig::from_env(&env(&[
        ("AICORTEX_EMBED_MODEL", "remote-model"),
        ("AICORTEX_EMBED_DIMS", "2"),
        ("AICORTEX_EMBED_MODELS_DIR", models.to_str().expect("utf-8")),
        ("AICORTEX_EMBED_WEIGHTS_FILE", "absent.safetensors"),
        ("AICORTEX_EMBED_WEIGHTS_URL", "https://models.example/m"),
        ("AICORTEX_EMBED_WEIGHTS_SHA256", &sha),
        ("AICORTEX_EMBED_TOKENIZER_FILE", "tokenizer.json"),
        ("AICORTEX_EMBED_TOKENIZER_URL", "https://models.example/t"),
        ("AICORTEX_EMBED_TOKENIZER_SHA256", &sha),
    ]))
    .expect("configuration parses");
    activate_provider(&store, &Recorder::default(), UnixSeconds::new(3))
        .await
        .expect("activates");
    insert(&store, SCOPE, "active", SHORT).await;

    // Without the tokenizer the tokens are unknown; the cost is still zero.
    let preview = preview_scope(&store, &config, &chunker(), SCOPE)
        .await
        .expect("previews");
    assert_eq!(preview.input_tokens, None);
    assert_eq!(preview.cost, CostEstimate::Local);

    std::fs::write(models.join("tokenizer.json"), TOKENIZER).expect("tokenizer");
    let before = row_counts(&store).await;
    let preview = preview_scope(&store, &config, &chunker(), SCOPE)
        .await
        .expect("previews");
    assert_eq!(preview.chunks_to_embed, 1);
    assert_eq!(preview.input_tokens, Some(2), "counted by the tokenizer");
    assert_eq!(preview.cost, CostEstimate::Local);
    assert_eq!(row_counts(&store).await, before);

    // B-3: its pass takes no cap, so one is refused and not ignored.
    let by = Sub::new("operator-1");
    let approved = cap(100, "USD");
    let pass = (SCOPE, None, 10);
    let at = UnixSeconds::new(10);
    let refused = request_pass(
        &store,
        &config,
        &chunker(),
        pass,
        Some((&approved, &by)),
        at,
    )
    .await;
    assert!(matches!(refused, Err(Error::Validation(_))), "{refused:?}");
    assert_eq!(row_counts(&store).await, before);
    let staged = request_pass(&store, &config, &chunker(), pass, None, at)
        .await
        .expect("the pass stages without a cap");
    assert_eq!(staged.staged, 1);
    fixture.shutdown().await;
}

#[test]
fn declared_prices_are_whole_micro_units_and_costs_round_up() {
    for (key, value) in [
        (PRICE.0, "-1"),
        (PRICE.0, "0.5"),
        (PRICE.0, "NaN"),
        (CURRENCY.0, "usd"),
        (CURRENCY.0, "dollars"),
        (CURRENCY.0, ""),
        (BYTES.0, "0"),
        (BYTES.0, "3.5"),
        (MAXIMUM.0, "-1"),
        (MAXIMUM.0, "2499999"),
        (OVERHEAD.0, "-1"),
        (OVERHEAD.0, "0.5"),
    ] {
        let error = remote(&[BYTES, PRICE, CURRENCY, MAXIMUM, OVERHEAD, (key, value)])
            .expect_err("a malformed declaration is refused");
        assert!(error.to_string().contains(key), "{key}={value}: {error}");
    }
    let price = |micros| DeclaredPrice {
        micros_per_million_tokens: micros,
        currency: "USD".to_owned(),
    };
    assert_eq!(price(20_000).cost_micros(0).expect("fits"), 0);
    assert_eq!(price(20_000).cost_micros(1).expect("fits"), 1);
    assert_eq!(price(20_000).cost_micros(50).expect("fits"), 1);
    assert_eq!(price(20_000).cost_micros(51).expect("fits"), 2);
    assert!(price(u64::MAX).cost_micros(u64::MAX).is_err());
}

/// A remote provider that costs one micro-unit a byte and one a request, and
/// reports what the test tells it to.
#[derive(Clone, Debug)]
struct Billed {
    seen: Recorder,
    price: Option<BatchPrice>,
    reports: Option<u64>,
    fails: bool,
}

impl Billed {
    fn new() -> Self {
        Self {
            seen: Recorder::default(),
            price: Some(BatchPrice {
                bytes_per_token: 1,
                maximum: DeclaredPrice {
                    micros_per_million_tokens: 1_000_000,
                    currency: "USD".to_owned(),
                },
                overhead_tokens: 1,
            }),
            reports: None,
            fails: false,
        }
    }
}

impl EmbeddingProvider for Billed {
    fn id(&self) -> ModelId {
        self.seen.id()
    }

    fn dims(&self) -> u16 {
        self.seen.dims()
    }

    fn normalized(&self) -> bool {
        self.seen.normalized()
    }

    async fn embed(&self, batch: &[&str]) -> Result<Vec<Vector>, Error> {
        let vectors = self.seen.embed(batch).await?;
        if self.fails {
            return Err(Error::Upstream("the provider failed".to_owned()));
        }
        Ok(vectors)
    }

    fn billing(&self) -> Billing {
        Billing::Remote(self.price.clone())
    }

    async fn embed_billed(&self, batch: &[&str]) -> Result<Embedded, Error> {
        Ok(Embedded {
            vectors: self.embed(batch).await?,
            billed_tokens: self.reports,
        })
    }
}

/// The ceiling of a batch that is [`SHORT`].
const CEILING: u64 = 10;

/// Later than any wait of held work.
const DAY: u64 = 24 * 60 * 60;

/// A store with the model active and `memories` staged by a pass.
async fn staged(memories: usize) -> (Fixture, StoreHandle) {
    let fixture = Fixture::migrated().await;
    let store = fixture.handle();
    activate_provider(&store, &Recorder::default(), UnixSeconds::new(3))
        .await
        .expect("activates");
    for _ in 0..memories {
        insert(&store, SCOPE, "active", SHORT).await;
    }
    let pass = reembed_scope(&store, SCOPE, None, 100, UnixSeconds::new(10))
        .await
        .expect("the pass stages");
    assert_eq!(usize::try_from(pass.staged).unwrap(), memories);
    (fixture, store)
}

async fn authorize(store: &StoreHandle, cap_micros: u64, currency: &str) -> SpendStatus {
    authorize_at(store, cap_micros, currency, 10).await
}

async fn authorize_at(
    store: &StoreHandle,
    cap_micros: u64,
    currency: &str,
    now: u64,
) -> SpendStatus {
    let grant = SpendGrant {
        scope_id: SCOPE.to_owned(),
        revision: 1,
        cap_micros,
        currency: currency.to_owned(),
    };
    let nothing = TxnBuilder::new();
    match EmbeddingSpendRepo::new()
        .authorize(store, &grant, nothing, UnixSeconds::new(now))
        .await
        .expect("authorizes")
    {
        Authorized::Recorded(status) => status,
        Authorized::Refused(status) => panic!("the cap is refused: {status:?}"),
    }
}

async fn spent(store: &StoreHandle) -> SpendStatus {
    let status = EmbeddingSpendRepo::new().status(store, SCOPE, 1).await;
    status.expect("status reads").expect("authorized")
}

/// Drain with a retry budget of one attempt, so that whatever counts against
/// it is dead at once.
async fn drain(store: &StoreHandle, provider: &Billed, holder: &str, now: u64) -> WorkerReport {
    drain_some(
        store,
        provider,
        holder,
        now,
        default_worker_config().batch_size,
    )
    .await
}

/// [`drain`], taking at most `batch_size` items.
async fn drain_some(
    store: &StoreHandle,
    provider: &Billed,
    holder: &str,
    now: u64,
    batch_size: u32,
) -> WorkerReport {
    let model = ModelRegistry::active(store).await.unwrap().unwrap();
    let config = WorkerConfig {
        batch_size,
        retry: RetryPolicy {
            max_attempts: 1,
            ..default_worker_config().retry
        },
        ..default_worker_config()
    };
    EmbeddingWorker::new(provider.clone(), model, chunker(), config, holder)
        .expect("worker")
        .drain(store, UnixSeconds::new(now))
        .await
        .expect("drains")
}

async fn queue(store: &StoreHandle) -> QueueHealth {
    let health = queue_health(store, SCOPE, UnixSeconds::new(20)).await;
    health.expect("queue reads")
}

/// How many attempts were recorded under a class.
async fn attempts(store: &StoreHandle, class: &str) -> i64 {
    let rows: Vec<CountRow> = store
        .query_consistent(
            "SELECT COUNT(*) AS count FROM rahi_processing_attempt WHERE error_class = ?1",
            vec![Value::from(class)],
        )
        .await
        .expect("attempts count");
    rows[0].count
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr003_fr004_a_pass_pauses_at_its_cap_and_a_raise_resumes_it() {
    let (fixture, store) = staged(3).await;
    let provider = Billed::new();
    authorize(&store, 2 * CEILING + 5, "USD").await;
    let report = drain(&store, &provider, "one", 11).await;
    let expected = WorkerReport {
        claimed: 3,
        completed: 2,
        held: 1,
        ..WorkerReport::default()
    };
    assert_eq!(report, expected);
    assert_eq!(provider.seen.calls().len(), 2);
    let paused = spent(&store).await;
    assert!(paused.paused);
    assert_eq!((paused.spent_micros, paused.remaining_micros), (20, 5));
    // Held work is neither pending nor dead, and sets no age to alert on.
    let held = QueueHealth {
        held: 1,
        ..QueueHealth::default()
    };
    assert_eq!(queue(&store).await, held);

    // No more work of the pass is staged, and a capture is embedded (B-8).
    let capture = insert(&store, SCOPE, "active", SHORT).await;
    let refused = reembed_scope(&store, SCOPE, None, 100, UnixSeconds::new(12)).await;
    assert!(matches!(refused, Err(Error::Conflict(_))), "{refused:?}");
    let model = ModelRegistry::active(&store).await.unwrap().unwrap();
    let mut txn = TxnBuilder::new();
    stage_live_embedding(&mut txn, SCOPE, capture, &model, UnixSeconds::new(12)).unwrap();
    store.txn(txn.into_statements()).await.unwrap();
    let report = drain(&store, &provider, "one", 13).await;
    assert_eq!((report.claimed, report.completed), (1, 1));
    // Work that comes due while the pass is still paused is held again.
    let report = drain(&store, &provider, "one", 11 + DAY).await;
    assert_eq!((report.completed, report.held), (0, 1));
    assert_eq!(
        spent(&store).await.spent_micros,
        20,
        "the capture is not metered"
    );

    authorize(&store, 3 * CEILING, "USD").await;
    let report = drain(&store, &provider, "another", 11 + 3 * DAY).await;
    assert_eq!((report.completed, report.held), (1, 0));
    assert_eq!(spent(&store).await.spent_micros, 30);
    assert_eq!(queue(&store).await, QueueHealth::default());
    assert_eq!(provider.seen.calls().len(), 4);
    fixture.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn held_work_never_becomes_dead_however_often_it_is_held_or_its_claim_expires() {
    let (fixture, store) = staged(1).await;
    let provider = Billed::new();
    authorize(&store, CEILING - 1, "USD").await;
    let mut now = 11;
    for _ in 0..5 {
        let report = drain(&store, &provider, "one", now).await;
        assert_eq!((report.held, report.dead, report.failed), (1, 0, 0));
        now += DAY + 1;
        // A worker claims it and is gone before it can put it back.
        let claims = Work::next(
            &store,
            EMBEDDING_NAMESPACE,
            &embedding_processor(1),
            "gone",
            Duration::from_secs(60),
            UnixSeconds::new(now),
            1,
        )
        .await
        .expect("claims");
        assert_eq!(claims.len(), 1);
        now += 61;
    }
    assert_eq!(attempts(&store, CAP_REACHED).await, 5);
    assert_eq!(queue(&store).await.dead, 0);
    assert!(provider.seen.calls().is_empty());

    // Nor does it when the cap is raised: the claim that expired since it was
    // last held was made while nothing could be spent on it.
    authorize_at(&store, CEILING, "USD", now).await;
    let report = drain(&store, &provider, "one", now + 1).await;
    assert_eq!((report.completed, report.dead), (1, 0));
    fixture.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn work_that_failed_for_another_reason_is_not_counted_as_held() {
    let (fixture, store) = staged(1).await;
    let claims = Work::next(
        &store,
        EMBEDDING_NAMESPACE,
        &embedding_processor(1),
        "one",
        Duration::from_secs(60),
        UnixSeconds::new(11),
        1,
    )
    .await
    .expect("claims");
    let mut txn = TxnBuilder::new();
    let failure = FailureDetail {
        class: "upstream".to_owned(),
        detail: None,
    };
    let retry = default_worker_config().retry;
    Work::fail(&mut txn, &claims[0], &failure, &retry, UnixSeconds::new(12)).unwrap();
    store.txn(txn.into_statements()).await.unwrap();
    let health = queue(&store).await;
    assert_eq!((health.held, health.pending), (0, 1));
    fixture.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b4_nothing_of_a_pass_is_sent_without_a_cap_or_a_price() {
    let (fixture, store) = staged(1).await;
    let provider = Billed::new();
    let unpriced = Billed {
        price: None,
        ..provider.clone()
    };
    assert_eq!(drain(&store, &provider, "one", 11).await.held, 1);
    authorize(&store, 1000, "EUR").await;
    let mut now = 11;
    for provider in [&provider, &unpriced] {
        now += DAY + 1;
        let report = drain(&store, provider, "one", now).await;
        assert_eq!((report.held, report.dead), (1, 0));
    }
    assert_eq!(attempts(&store, NOT_AUTHORIZED).await, 3);
    assert_eq!(spent(&store).await.spent_micros, 0);
    assert!(provider.seen.calls().is_empty());
    fixture.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr007_a_report_above_the_ceiling_is_settled_and_pauses_the_pass() {
    let (fixture, store) = staged(2).await;
    let provider = Billed {
        reports: Some(25),
        ..Billed::new()
    };
    authorize(&store, 2 * CEILING, "USD").await;
    let report = drain(&store, &provider, "one", 11).await;
    assert_eq!((report.completed, report.held), (1, 1));
    let status = spent(&store).await;
    assert!(status.paused);
    assert_eq!((status.spent_micros, status.overrun_micros), (25, 15));
    let repo = EmbeddingSpendRepo::new();
    let overruns = repo.overruns(&store, SCOPE, 1, 10).await.unwrap();
    assert_eq!(overruns.len(), 1);
    assert_eq!(
        (overruns[0].ceiling_micros, overruns[0].reported_micros),
        (10, 25)
    );
    fixture.shutdown().await;
}

/// B-5, D-10, D-19: a report too large to be an amount cannot be settled, so the
/// ceiling stands and the memory is embedded.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b5_a_report_that_is_no_amount_leaves_the_debit_at_its_ceiling() {
    let (fixture, store) = staged(2).await;
    authorize(&store, 5 * CEILING, "USD").await;
    for (reports, now, spent_after) in [
        (aicortex_store::MAX_SPEND_MICROS + 1, 11, CEILING),
        (u64::MAX, 12, 2 * CEILING),
    ] {
        let provider = Billed {
            reports: Some(reports),
            ..Billed::new()
        };
        let report = drain_some(&store, &provider, "one", now, 1).await;
        assert_eq!((report.completed, report.held, report.failed), (1, 0, 0));
        let status = spent(&store).await;
        assert_eq!(status.spent_micros, spent_after);
        assert_eq!((status.overrun_micros, status.paused), (0, false));
    }
    fixture.shutdown().await;
}

/// D-18: held work is looked at again after half an hour at the earliest, and
/// after half a day once it was held often.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn held_work_waits_longer_each_time_up_to_a_day() {
    let (fixture, store) = staged(1).await;
    let provider = Billed::new();
    authorize(&store, CEILING - 1, "USD").await;
    let mut now = 11;
    assert_eq!(drain(&store, &provider, "one", now).await.held, 1);
    let early = drain(&store, &provider, "one", now + 29 * 60).await;
    assert_eq!(early.claimed, 0, "held again within half an hour");
    let due = drain(&store, &provider, "one", now + 60 * 60 + 1).await;
    assert_eq!(due.held, 1, "the first wait is an hour at most");
    now += 60 * 60 + 1;
    for _ in 0..6 {
        now += DAY + 1;
        assert_eq!(drain(&store, &provider, "one", now).await.held, 1);
    }
    let early = drain(&store, &provider, "one", now + DAY / 2 - 60).await;
    assert_eq!(early.claimed, 0, "held again within half a day");
    fixture.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b5_a_report_frees_what_was_not_billed_and_a_failed_call_frees_nothing() {
    let (fixture, store) = staged(3).await;
    let cheap = Billed {
        reports: Some(4),
        ..Billed::new()
    };
    authorize(&store, 2 * CEILING, "USD").await;
    let report = drain(&store, &cheap, "one", 11).await;
    assert_eq!((report.completed, report.held), (3, 0));
    assert_eq!(spent(&store).await.spent_micros, 12);
    fixture.shutdown().await;

    let (fixture, store) = staged(1).await;
    let failing = Billed {
        fails: true,
        ..Billed::new()
    };
    authorize(&store, 2 * CEILING, "USD").await;
    let report = drain(&store, &failing, "one", 11).await;
    assert_eq!(
        (report.dead, report.held),
        (1, 0),
        "a real failure still counts"
    );
    assert_eq!(spent(&store).await.spent_micros, CEILING);
    fixture.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr008_two_workers_dispatch_one_batch_against_a_cap_for_one() {
    let (fixture, store) = staged(2).await;
    let provider = Billed::new();
    authorize(&store, CEILING, "USD").await;
    let (one, two) = tokio::join!(
        drain(&store, &provider, "one", 11),
        drain(&store, &provider, "two", 11)
    );
    assert_eq!(one.completed + two.completed, 1);
    assert_eq!(one.held + two.held, 1);
    assert_eq!(provider.seen.calls().len(), 1);
    assert_eq!(spent(&store).await.spent_micros, CEILING);
    fixture.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claims_that_expire_after_a_raise_still_use_up_the_budget() {
    let (fixture, store) = staged(1).await;
    let provider = Billed::new();
    authorize(&store, CEILING, "USD").await;
    let claims = Work::next(
        &store,
        EMBEDDING_NAMESPACE,
        &embedding_processor(1),
        "gone",
        Duration::from_secs(60),
        UnixSeconds::new(11),
        1,
    )
    .await
    .expect("claims");
    assert_eq!(claims.len(), 1);
    let report = drain(&store, &provider, "one", 100).await;
    assert_eq!((report.dead, report.held, report.completed), (1, 0, 0));
    fixture.shutdown().await;
}

#[test]
fn b5_a_batch_has_a_price_only_when_all_of_it_is_declared() {
    let all = [BYTES, PRICE, CURRENCY, MAXIMUM, OVERHEAD];
    let price = |extra: &[(&str, &str)]| match remote(extra).expect("parses") {
        EmbeddingConfig::Remote(remote) => remote.batch_price(),
        other => panic!("not remote: {other:?}"),
    };
    let declared = price(&all).expect("all of it is declared");
    // Seven tokens a request and three for nine bytes, at the maximum price.
    assert_eq!(declared.ceiling_micros(&[SHORT]).expect("fits"), 30);
    for missing in [BYTES, MAXIMUM, OVERHEAD] {
        let rest: Vec<_> = all.into_iter().filter(|pair| *pair != missing).collect();
        let why = price(&rest).expect_err("nothing is assumed");
        assert!(why.contains(missing.0), "{why}");
    }
}

fn cap(micros: u64, currency: &str) -> CostCap {
    CostCap {
        micros,
        currency: currency.to_owned(),
    }
}

/// The payloads of the authorization Decisions staged so far, oldest first.
async fn approvals(store: &StoreHandle) -> Vec<serde_json::Value> {
    let rows: Vec<NameRow> = store
        .query_consistent(
            "SELECT decision AS name FROM decision_outbox ORDER BY decision_id",
            vec![],
        )
        .await
        .expect("the outbox reads");
    rows.iter()
        .map(|row| serde_json::from_str(&row.name).expect("a Decision"))
        .collect()
}

/// B-4, B-6; FR-002, FR-006: nothing of a remote pass is staged or recorded
/// without a cap an operator approved, and each approval is one Decision.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr002_fr006_a_remote_pass_needs_a_cap_and_each_cap_is_one_decision() {
    let fixture = Fixture::migrated().await;
    let store = fixture.handle();
    let provider = Recorder::default();
    activate_provider(&store, &provider, UnixSeconds::new(3))
        .await
        .expect("activates");
    let scope = Scope::personal(Sub::new("owner"));
    let id = ScopeId::of(&scope).as_str().to_owned();
    store
        .execute(
            "INSERT INTO scope (scope_id, owner, kind, key, created)
             VALUES (?1, 'owner', 'personal', '', 1)",
            vec![Value::from(id.as_str())],
        )
        .await
        .expect("the scope inserts");
    for _ in 0..2 {
        insert(&store, &id, "active", SHORT).await;
    }
    let priced = remote(&[BYTES, PRICE, CURRENCY, MAXIMUM, OVERHEAD]).expect("parses");
    let by = Sub::new("operator-1");
    let ask = async |config: &EmbeddingConfig, cap: Option<&CostCap>, cursor: Option<&str>| {
        let approved = cap.map(|cap| (cap, &by));
        let pass = (id.as_str(), cursor, 1);
        request_pass(
            &store,
            config,
            &chunker(),
            pass,
            approved,
            UnixSeconds::new(10),
        )
        .await
    };

    let before = row_counts(&store).await;
    for (what, extra) in [
        ("no price", vec![BYTES, OVERHEAD]),
        ("no maximum", vec![BYTES, PRICE, CURRENCY, OVERHEAD]),
        ("no overhead", vec![BYTES, PRICE, CURRENCY, MAXIMUM]),
        ("no counting", vec![PRICE, CURRENCY, MAXIMUM, OVERHEAD]),
    ] {
        let config = remote(&extra).expect("parses");
        let error = ask(&config, Some(&cap(100, "USD")), None).await;
        let error = error.expect_err(what).to_string();
        assert!(error.contains("pricing unknown"), "{what}: {error}");
    }
    for (cursor, limit) in [(Some("nothing"), 1), (None, 0), (None, 100_000)] {
        let approved = cap(100, "USD");
        let pass = (id.as_str(), cursor, limit);
        let approved = Some((&approved, &by));
        let at = UnixSeconds::new(10);
        request_pass(&store, &priced, &chunker(), pass, approved, at)
            .await
            .expect_err("a request that can stage nothing approves nothing");
    }
    for refused in [None, Some(cap(0, "USD")), Some(cap(100, "EUR"))] {
        ask(&priced, refused.as_ref(), None)
            .await
            .expect_err("the request is refused");
    }
    assert_eq!(
        row_counts(&store).await,
        before,
        "a refusal wrote something"
    );

    let first = ask(&priced, Some(&cap(100, "USD")), None)
        .await
        .expect("the pass is authorized");
    assert_eq!(first.staged, 1);
    // The next page belongs to the pass that was approved.
    let next = first.cursor.as_ref().map(ToString::to_string);
    let second = ask(&priced, None, next.as_deref()).await.expect("goes on");
    assert_eq!(second.staged, 1);

    for refused in [99, 100] {
        let error = ask(&priced, Some(&cap(refused, "USD")), None).await;
        let error = error.expect_err("not a raise").to_string();
        assert!(
            error.contains("100 USD") && error.contains("0 are spent"),
            "{error}"
        );
    }
    ask(&priced, Some(&cap(150, "USD")), None)
        .await
        .expect("a raise");

    let decisions = approvals(&store).await;
    assert_eq!(decisions.len(), 2, "{decisions:?}");
    for (decision, micros) in decisions.iter().zip([100, 150]) {
        assert_eq!(decision["actor"], "operator-1");
        let payload = &decision["payload"];
        assert_eq!(payload["scope"], scope.to_string());
        assert_eq!(payload["model_revision"], 1);
        assert_eq!(
            (&payload["cap_micros"], &payload["currency"]),
            (&micros.into(), &"USD".into())
        );
        assert_eq!(payload["preview"]["memories"], 2);
        assert_eq!(payload["preview"]["chunks_to_embed"], 2);
        assert_eq!(payload["preview"]["estimated_cost_micros"], 15);
    }
    let status = EmbeddingSpendRepo::new().status(&store, &id, 1).await;
    assert_eq!(status.unwrap().unwrap().authorized_micros, 150);
    assert!(provider.calls().is_empty());
    fixture.shutdown().await;
}

/// D-20: a later page carries no cap, and is staged only under an open
/// authorization of its own scope and revision in the provider's currency. One
/// that does carry a cap is a raise.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b6_a_later_page_needs_the_authorization_and_its_cap_is_a_raise() {
    let fixture = Fixture::migrated().await;
    let store = fixture.handle();
    activate_provider(&store, &Recorder::default(), UnixSeconds::new(3))
        .await
        .expect("activates");
    let scopes = ["owner", "other"].map(|owner| {
        let scope = Scope::personal(Sub::new(owner));
        (owner, ScopeId::of(&scope).as_str().to_owned())
    });
    for (owner, id) in &scopes {
        store
            .execute(
                "INSERT INTO scope (scope_id, owner, kind, key, created)
                 VALUES (?1, ?2, 'personal', '', 1)",
                vec![Value::from(id.as_str()), Value::from(*owner)],
            )
            .await
            .expect("the scope inserts");
        for _ in 0..4 {
            insert(&store, id, "active", SHORT).await;
        }
    }
    let [(_, id), (_, other)] = &scopes;
    let priced = remote(&[BYTES, PRICE, CURRENCY, MAXIMUM, OVERHEAD]).expect("parses");
    let euros = [BYTES, PRICE, (CURRENCY.0, "EUR"), MAXIMUM, OVERHEAD];
    let euros = remote(&euros).expect("parses");
    let unpriced = remote(&[BYTES, OVERHEAD]).expect("parses");
    let by = Sub::new("operator-1");
    let ask = async |config: &EmbeddingConfig, id: &str, cursor: &str, cap: Option<&CostCap>| {
        let approved = cap.map(|cap| (cap, &by));
        let pass = (id, Some(cursor).filter(|cursor| !cursor.is_empty()), 1);
        request_pass(
            &store,
            config,
            &chunker(),
            pass,
            approved,
            UnixSeconds::new(10),
        )
        .await
    };
    let recorded = async || {
        let status = EmbeddingSpendRepo::new().status(&store, id, 1).await;
        let status = status.unwrap().unwrap();
        (status.authorized_micros, approvals(&store).await.len())
    };

    let first = ask(&priced, id, "", Some(&cap(100, "USD"))).await;
    let page = first
        .expect("authorized")
        .cursor
        .expect("a cursor")
        .to_string();
    let before = row_counts(&store).await;

    // Another scope, another currency, or no price: not this authorization.
    for (what, config, scope) in [
        ("another scope", &priced, other),
        ("another currency", &euros, id),
        ("no price", &unpriced, id),
    ] {
        let answer = ask(config, scope, &page, None).await;
        assert!(answer.is_err(), "{what}: {answer:?}");
    }
    // A cap on a later page is a raise, or it is refused.
    for micros in [99, 100] {
        let answer = ask(&priced, id, &page, Some(&cap(micros, "USD"))).await;
        assert!(answer.is_err(), "{micros}: {answer:?}");
    }
    assert_eq!(
        row_counts(&store).await,
        before,
        "a refusal wrote something"
    );
    assert_eq!(recorded().await, (100, 1));

    let second = ask(&priced, id, &page, None).await.expect("goes on");
    let page = second.cursor.expect("a cursor").to_string();

    // A paused pass stages no page until a raise, which carries on from there.
    store
        .execute(
            "UPDATE embedding_spend SET paused = 1 WHERE scope_id = ?1 AND batch_id = ''",
            vec![Value::from(id.as_str())],
        )
        .await
        .expect("pauses");
    let before = row_counts(&store).await;
    ask(&priced, id, &page, None)
        .await
        .expect_err("it is paused");
    assert_eq!(row_counts(&store).await, before);
    let raised = ask(&priced, id, &page, Some(&cap(150, "USD"))).await;
    assert_eq!(raised.expect("a raise").staged, 1);
    assert_eq!(recorded().await, (150, 2));

    // Another revision is another pass.
    store
        .execute(
            "UPDATE embedding_spend SET model_revision = 2 WHERE scope_id = ?1",
            vec![Value::from(id.as_str())],
        )
        .await
        .expect("moves the authorization");
    ask(&priced, id, &page, None)
        .await
        .expect_err("this revision has none");
    fixture.shutdown().await;
}
