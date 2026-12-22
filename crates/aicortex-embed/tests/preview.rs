//! The re-embedding dry run (spec 049 B-2, B-3; FR-001, and the preview half
//! of FR-005), against the product's real migrations.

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

use aicortex_embed::operator::{preview_scope, reembed_scope};
use aicortex_embed::{
    ChunkConfig, Chunker, CostEstimate, DeclaredPrice, EmbeddingConfig, EmbeddingProvider,
    EmbeddingWorker, ModelId, ModelRegistry, Vector, activate_provider, default_worker_config,
    preview_reembedding,
};
use aicortex_types::{
    Actor, ActorId, Importance, Memory, MemoryBody, MemoryId, MemoryKind, MemoryParts, Provenance,
    Scope, SourceRef, SourceSystem, TrustClass,
};
use rahi_store::{
    EncKey, EncKeys, Store, StoreConfig, StoreHandle, StoreSecrets, Value, coordination_set,
    receipt_set,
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

async fn insert(store: &StoreHandle, scope: &str, status: &str, text: &str) {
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
    ] {
        let error = remote(&[BYTES, PRICE, CURRENCY, (key, value)])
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
