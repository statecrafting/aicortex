//! The product's metrics on a served cell, against `docs/operations.md` (spec
//! 043 B-5, FR-004).
#![forbid(unsafe_code)]
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::{
    collections::{BTreeMap, BTreeSet},
    net::{SocketAddr, TcpListener},
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use aicortex_curate::ReviewKind;
use aicortex_store::DeploymentCounts;
use rahi_store::{Statement, Store};

const DOCUMENT: &str = include_str!("../../../docs/operations.md");

/// Metrics with a label whose values are not known beforehand. They appear with
/// their first event, which a cell nobody uses does not have.
const ON_FIRST_USE: [&str; 2] = [
    "aicortex_outbound_calls_total",
    "aicortex_query_capture_total",
];

/// Two scopes, so that a figure is a sum.
const PLANTED: [&str; 4] = [
    "INSERT INTO scope (scope_id, owner, kind, key, created)
     VALUES ('one', 'sub-one', 'personal', '', 1), ('two', 'sub-two', 'personal', '', 1)",
    "INSERT INTO scope_counter (scope_id, kind, status, count)
     VALUES ('one', 'fact', 'active', 3), ('one', 'decision', 'active', 1),
            ('two', 'fact', 'active', 5), ('two', 'fact', 'erased', 2)",
    "INSERT INTO review_item (item_id, scope_id, kind, subject, created, state)
     VALUES ('a', 'one', 'quarantine', 'm1', 1, 'open'),
            ('b', 'two', 'quarantine', 'm2', 1, 'open'),
            ('c', 'two', 'stale_memory', 'm3', 1, 'withdrawn')",
    "INSERT INTO curation_run (run_id, scope_id, worker, state, plan_digest, partial,
        planned_retirements, planned_creations, window_used, valve_limit, live_outputs,
        started, finished)
     VALUES ('r', 'one', 'expire', 'completed', 'd', 0, 0, 0, 0, 1, 0, 1, 2)",
];

fn free_addr() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("free loopback port");
    listener.local_addr().expect("bound address")
}

fn env_of(data: &Path) -> BTreeMap<String, String> {
    let listen = free_addr();
    [
        ("RAHI_PUBLIC_URL", format!("http://{listen}")),
        ("RAHI_LISTEN_ADDR", listen.to_string()),
        ("RAHI_DATA_DIR", data.display().to_string()),
        ("RAHI_HIQLITE_API_ADDR", free_addr().to_string()),
        ("RAHI_HIQLITE_RAFT_ADDR", free_addr().to_string()),
        ("RAHI_RAUTHY_MODE", "none".to_owned()),
    ]
    .map(|(name, value)| (name.to_owned(), value))
    .into()
}

/// A running verb and what it says. It is killed when the test is done.
struct Running {
    child: Child,
    log: tempfile::NamedTempFile,
}

impl Running {
    fn start(verb: &str, env: &BTreeMap<String, String>) -> Self {
        let log = tempfile::NamedTempFile::new().unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_aicortex"))
            .arg(verb)
            .env_clear()
            .envs(env)
            .stdout(Stdio::null())
            .stderr(log.reopen().unwrap())
            .spawn()
            .unwrap();
        Self { child, log }
    }

    fn said(&self) -> String {
        String::from_utf8_lossy(&std::fs::read(self.log.path()).unwrap()).into_owned()
    }

    fn finish(mut self) -> (bool, String) {
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return (status.success(), self.said());
            }
            assert!(Instant::now() < deadline, "still running: {}", self.said());
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A migrated deployment. Another process can take a released port in between;
/// then it starts over with a new store, which knows itself by its ports.
fn deployed() -> (tempfile::TempDir, BTreeMap<String, String>) {
    for _ in 0..5 {
        let data = tempfile::tempdir().unwrap();
        let env = env_of(data.path());
        let done = ["first-boot", "migrate"].map(|verb| Running::start(verb, &env).finish());
        if done.iter().all(|(done, _)| *done) {
            return (data, env);
        }
        let lost = done.iter().any(|(_, said)| said.contains("already in use"));
        assert!(lost, "{done:?}");
    }
    panic!("no deployment could be prepared")
}

/// The metrics the document lists, with their type.
fn documented() -> BTreeMap<&'static str, &'static str> {
    DOCUMENT
        .lines()
        .filter_map(|line| line.strip_prefix("| `"))
        .map(|line| {
            let (name, rest) = line.split_once("` | ").unwrap();
            (name, rest.split(" | ").next().unwrap())
        })
        .collect()
}

/// The metrics a page declares, with their type.
fn declared(page: &str) -> BTreeMap<&str, &str> {
    page.lines()
        .filter_map(|line| line.strip_prefix("# TYPE "))
        .filter_map(|line| line.split_once(' '))
        .filter(|(name, _)| name.starts_with("aicortex_"))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr004_a_served_cell_shows_every_documented_metric_and_no_other() {
    let (_data, env) = deployed();
    let config = rahi_types::Config::from_env(&env).unwrap();
    let secrets = rahi_ops::KeySet::of(&config).store_secrets().unwrap();
    let config = rahi_ops::store_config(&config, &env, secrets).unwrap();
    let store = Store::open(&config).await.unwrap();
    let planted = PLANTED.map(|sql| Statement::with_params(sql, vec![]));
    store.handle().txn(planted.to_vec()).await.unwrap();
    // Out of time before the first scope: nothing counted, and it says so.
    let cut = DeploymentCounts::read(&store.handle(), Duration::ZERO).await;
    assert_eq!(cut.unwrap(), DeploymentCounts::default());
    store.shutdown().await.unwrap();

    let mut cell = Running::start("serve", &env);
    let url = format!("{}/metrics", env.get("RAHI_PUBLIC_URL").unwrap());
    let counted = "aicortex_memories{status=\"active\"} 9";
    let deadline = Instant::now() + Duration::from_secs(120);
    let page = loop {
        if let Ok(answer) = reqwest::get(&url).await {
            let page = answer.text().await.unwrap_or_default();
            if page.lines().any(|line| line == counted) {
                break page;
            }
        }
        let ended = cell.child.try_wait().unwrap();
        assert!(ended.is_none(), "serve ended: {}", cell.said());
        assert!(Instant::now() < deadline, "the memories are not counted");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };

    // An operator's route answers nobody who has not signed in (FR-003).
    for path in ["operator/scopes", "operator/dead-letters?scope_id=one"] {
        let route = format!("{}/{path}", env.get("RAHI_PUBLIC_URL").unwrap());
        assert_eq!(reqwest::get(&route).await.unwrap().status(), 401, "{path}");
    }

    let mut expected = documented();
    for name in ON_FIRST_USE {
        assert!(expected.remove(name).is_some(), "{name} is not documented");
    }
    assert_eq!(declared(&page), expected);

    for line in [
        "aicortex_memories{status=\"erased\"} 2",
        "aicortex_memories{status=\"quarantined\"} 0",
        "aicortex_review_items_open{kind=\"quarantine\"} 2",
        "aicortex_review_items_open{kind=\"stale_memory\"} 0",
        "aicortex_curation_runs_recorded{state=\"completed\"} 1",
        "aicortex_counts_partial 0",
        "aicortex_gate_verdicts_total{reason=\"none\",verdict=\"admit\"} 0",
        "aicortex_recall_channel_seconds_count{channel=\"vector\"} 0",
        "aicortex_recall_channel_seconds_count{channel=\"graph\"} 0",
    ] {
        assert!(page.lines().any(|shown| shown == line), "{line}");
    }

    // No label says whose memories they are.
    let labels: BTreeSet<_> = page
        .lines()
        .filter(|line| line.starts_with("aicortex_"))
        .filter_map(|line| line.split_once('{'))
        .filter_map(|(_, rest)| rest.split_once('='))
        .map(|(label, _)| label)
        .collect();
    assert_eq!(
        labels,
        BTreeSet::from(["channel", "kind", "reason", "state", "status"])
    );
    let kinds = page
        .lines()
        .filter(|line| line.starts_with("aicortex_review_items_open{"))
        .count();
    assert_eq!(kinds, ReviewKind::ALL.len());
}

/// One extraction given up by the running extractor in scope `one`, one by an
/// earlier version, which nobody can put back, and an active embedding model
/// that a cell without a provider cannot serve.
const DEGRADED: [&str; 3] = [
    "INSERT INTO rahi_processing (key_digest, revision, processor, processor_revision,
        tenant, namespace, key, state, attempt, created_at)
     VALUES ('k1', 1, 'extract.r2', 'x', 'one', 'aicortex.memory', 'm1', 'dead', 5, 1),
            ('k2', 1, 'extract.r1', 'x', 'one', 'aicortex.memory', 'm2', 'dead', 5, 1)",
    "INSERT INTO rahi_processing_attempt (key_digest, revision, processor,
        processor_revision, attempt, outcome, error_class, started_at, ended_at)
     VALUES ('k1', 1, 'extract.r2', 'x', 5, 'dead', 'failed', 1, 1)",
    "INSERT INTO embedding_model (model_id, revision, dims, normalized, first_seen, active)
     VALUES ('planted-model', 1, 4, 1, 1, 1)",
];

async fn plant(env: &BTreeMap<String, String>, rows: &[&'static str]) {
    let config = rahi_types::Config::from_env(env).unwrap();
    let secrets = rahi_ops::KeySet::of(&config).store_secrets().unwrap();
    let config = rahi_ops::store_config(&config, env, secrets).unwrap();
    let store = Store::open(&config).await.unwrap();
    let planted = rows.iter().map(|sql| Statement::with_params(*sql, vec![]));
    store.handle().txn(planted.collect()).await.unwrap();
    store.shutdown().await.unwrap();
}

/// Serve until `/readyz` answers `wanted`, and give the metrics page of then.
/// Every answer of a cell that serves is a 200, whatever it reports.
async fn ready_as(env: &BTreeMap<String, String>, wanted: &str) -> String {
    let mut cell = Running::start("serve", env);
    let origin = env.get("RAHI_PUBLIC_URL").unwrap();
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut last = String::new();
    loop {
        if let Ok(answer) = reqwest::get(format!("{origin}/readyz")).await {
            let status = answer.status();
            last = answer.text().await.unwrap_or_default();
            if last.contains("\"status\":\"ready\"") {
                assert_eq!(status, 200, "{last}");
            }
            if last == wanted {
                assert_eq!(status, 200);
                let page = reqwest::get(format!("{origin}/metrics")).await.unwrap();
                return page.text().await.unwrap();
            }
        }
        let ended = cell.child.try_wait().unwrap();
        assert!(ended.is_none(), "serve ended: {}", cell.said());
        assert!(Instant::now() < deadline, "/readyz says {last}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn shows(page: &str, line: &str) {
    assert!(page.lines().any(|shown| shown == line), "{line} in {page}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b6_a_degraded_cell_says_so_and_stays_ready() {
    let (_data, env) = deployed();
    let healthy = r#"{"ledger":"verified","status":"ready","store":"up"}"#;
    let page = ready_as(&env, healthy).await;
    shows(&page, "rahi_cell_readiness{check=\"dead_letters\"} 1");
    shows(&page, "rahi_cell_readiness{check=\"embedding_model\"} 1");

    // A deployment of its own: a cell that was killed leaves its store locked.
    let (_data, env) = deployed();
    let [work, attempt, model] = DEGRADED;
    plant(&env, &[PLANTED[0], work, attempt, model]).await;
    // The names and nothing else: no count, no scope and no model.
    let degraded = r#"{"degraded":["embedding_model","dead_letters"],"ledger":"verified","status":"ready","store":"up"}"#;
    let page = ready_as(&env, degraded).await;
    shows(&page, "rahi_cell_readiness{check=\"dead_letters\"} 0");
    shows(&page, "rahi_cell_readiness{check=\"embedding_model\"} 0");
    shows(&page, "aicortex_extraction_dead_letters 1");
    shows(&page, "aicortex_extraction_partial 0");
}
