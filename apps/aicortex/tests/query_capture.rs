//! The timed removal of captured queries on a real in-process node (spec 040
//! B-11, 041 FR-008).
#![forbid(unsafe_code)]
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use aicortex::{Aicortex, query_capture_service, search_surface};
use rahi_cli::Cell;
use rahi_store::{EncKey, EncKeys, Statement, Store, StoreConfig, StoreHandle, StoreSecrets};
use std::{
    collections::BTreeMap,
    net::{SocketAddr, TcpListener},
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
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
    capture_id: String,
}

async fn left(store: &StoreHandle) -> Vec<String> {
    let rows: Vec<Left> = store
        .query_consistent(
            "SELECT capture_id FROM query_capture ORDER BY capture_id",
            vec![],
        )
        .await
        .unwrap();
    rows.into_iter().map(|row| row.capture_id).collect()
}

/// FR-008: the service removes what has expired, in batches until none is left,
/// keeps what lives, and stops while it waits.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr008_expired_queries_are_removed_without_anybody_asking() {
    let fixture = Fixture::migrated().await;
    let store = fixture.handle();
    // More than one pass removes, all long expired, and one that has not.
    let queries =
        "INSERT INTO query_capture (scope_id, capture_id, query, filter, captured, expires)
        WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 501)
        SELECT 's', 'old ' || i, 'q', '{}', 1, 2 FROM n
        UNION ALL SELECT 's', 'live', 'q', '{}', 1, 4000000000";
    store
        .txn(vec![Statement::with_params(queries, vec![])])
        .await
        .unwrap();
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let worker = tokio::spawn(query_capture_service::work(store.clone(), move || {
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
        .expect("the expired queries go");
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(5), worker)
        .await
        .expect("the wait is interrupted")
        .expect("the service does not panic")
        .expect("the service stops");
    drop(store);
    fixture.shutdown().await;
}

/// The variables a verb of a deployment under `data` is started with.
fn env_of(data: &Path) -> BTreeMap<String, String> {
    let listen = free_addr();
    [
        ("RAHI_PUBLIC_URL", format!("http://{listen}")),
        ("RAHI_LISTEN_ADDR", listen.to_string()),
        ("RAHI_DATA_DIR", data.display().to_string()),
        ("RAHI_HIQLITE_API_ADDR", free_addr().to_string()),
        ("RAHI_HIQLITE_RAFT_ADDR", free_addr().to_string()),
        ("RAHI_RAUTHY_MODE", "none".to_owned()),
        (search_surface::SCRUB_PATTERNS, "BK-#+".to_owned()),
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

    /// Whether the verb succeeded, and what it said. A `serve` that does start
    /// never ends by itself, so the wait has an end.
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

/// A migrated deployment. Another process can take a released port in between.
/// It starts over then, and with a new store, which knows itself by its ports.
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

/// D-29: `serve` does not start on a scrub pattern it cannot read, and does not
/// repeat it.
#[test]
fn d29_an_unreadable_scrub_pattern_stops_the_boot() {
    for _ in 0..5 {
        let (_data, mut env) = deployed();
        let patterns = "BK-#+;internal+".to_owned();
        env.insert(search_surface::SCRUB_PATTERNS.to_owned(), patterns);
        let (served, said) = Running::start("serve", &env).finish();
        if said.contains("already in use") {
            continue;
        }
        assert!(!served);
        assert!(said.contains(search_surface::SCRUB_PATTERNS), "{said}");
        assert!(said.contains("pattern 2"), "{said}");
        assert!(!said.contains("internal"), "{said}");
        return;
    }
    panic!("no port could be kept")
}

/// FR-008: a served cell runs the removal. Nobody asks for it here, and the
/// cell's own counter says that the expired row is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr008_a_served_cell_removes_expired_queries() {
    let (_data, env) = deployed();
    let config = rahi_types::Config::from_env(&env).unwrap();
    let secrets = rahi_ops::KeySet::of(&config).store_secrets().unwrap();
    let config = rahi_ops::store_config(&config, &env, secrets).unwrap();
    let store = Store::open(&config).await.unwrap();
    let query = "INSERT INTO query_capture (scope_id, capture_id, query, filter, captured, expires)
        VALUES ('s', 'old', 'q', '{}', 1, 2)";
    let planted = vec![Statement::with_params(query, vec![])];
    store.handle().txn(planted).await.unwrap();
    store.shutdown().await.unwrap();

    let mut cell = Running::start("serve", &env);
    let metrics = format!("{}/metrics", env.get("RAHI_PUBLIC_URL").unwrap());
    let deadline = Instant::now() + Duration::from_secs(120);
    let removed = |text: &str| {
        text.lines()
            .any(|line| line == "aicortex_query_capture_expired_total 1")
    };
    loop {
        if let Ok(answer) = reqwest::get(&metrics).await
            && removed(&answer.text().await.unwrap_or_default())
        {
            break;
        }
        let ended = cell.child.try_wait().unwrap();
        assert!(ended.is_none(), "serve ended: {}", cell.said());
        assert!(
            Instant::now() < deadline,
            "the expired query is still there"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
