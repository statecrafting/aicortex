//! What `aicortex preflight` says of the cell's reach (spec 041 B-7, FR-002,
//! FR-004, B-11).
#![forbid(unsafe_code)]
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::net::{SocketAddr, TcpListener};
use std::sync::Arc;
use std::time::Duration;

use aicortex::egress_status::{BACKUP_FEATURE, features, judged_features, verdict};
use aicortex::{Aicortex, ingest_surface};
use aicortex_api::Feature;
use aicortex_ingest::Registry;
use aicortex_ingest::upload::Staging;
use rahi_cli::{AppOutcome, AppVerdict, Cell};
use rahi_kernel::Manifest;
use rahi_ops::backup::{ENV_S3_ENDPOINT, ENV_S3_PATH_STYLE};
use rahi_ops::preflight::Verdict;
use rahi_store::{EncKey, EncKeys, Statement, Store, StoreConfig, StoreHandle, StoreSecrets};
use rahi_types::UnixSeconds;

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

/// The shipped manifest.
fn shipped() -> Manifest {
    Manifest::parse(Aicortex::MANIFEST).expect("the shipped manifest parses")
}

/// The shipped manifest with `host` declared and granted to `service`.
fn granting(host: &str, service: &str) -> String {
    let grant = format!(
        "[[capabilities]]\nid = \"models\"\nkind = \"http.egress\"\nresource = \"{host}\"\n\n\
         [services.{service}]\ncapabilities = [\"models\"]\n\n[app]\n"
    );
    let text = Aicortex::MANIFEST
        .replacen("\negress = []\n", &format!("\negress = [\"{host}\"]\n"), 1)
        .replacen("[app]\n", &grant, 1);
    let manifest = Manifest::parse(&text).expect("the manifest parses");
    assert_eq!(manifest.resources.egress.len(), 1);
    text
}

fn parsed(text: &str) -> Manifest {
    Manifest::parse(text).expect("the manifest parses")
}

fn environment(env: &[(&str, &str)]) -> BTreeMap<String, String> {
    env.iter()
        .map(|&(key, value)| (key.to_owned(), value.to_owned()))
        .collect()
}

fn sources() -> Registry {
    let staging = Arc::new(Staging::new(std::env::temp_dir().join("never-created")));
    ingest_surface::registry(&staging, &shipped())
}

fn enabled(env: &[(&str, &str)]) -> Vec<Feature> {
    features(&environment(env), &sources()).expect("readable")
}

const REMOTE: [(&str, &str); 4] = [
    ("AICORTEX_EMBED_PROVIDER", "remote"),
    ("AICORTEX_EMBED_MODEL", "remote-model"),
    ("AICORTEX_EMBED_DIMS", "8"),
    ("AICORTEX_EMBED_ENDPOINT", "https://models.example/v1/embed"),
];

fn feature(name: &str, host: &str) -> Feature {
    Feature {
        name: name.to_owned(),
        hosts: vec![host.to_owned()],
        service: None,
    }
}

/// The upload of a backup, which counts the grants of one service (076 B-4).
fn backup_to(host: &str) -> Feature {
    Feature {
        service: Some("rahi-backup".to_owned()),
        ..feature(BACKUP_FEATURE, host)
    }
}

/// B-3: nothing that needs a host is on by default, and each that is enabled
/// is named with the host it needs.
#[test]
fn b3_features_that_need_a_host_are_off_by_default() {
    assert_eq!(enabled(&[]), Vec::new());
    assert_eq!(
        enabled(&REMOTE),
        [feature("remote_embedding", "models.example")]
    );
    let mut storage = vec![(ENV_S3_ENDPOINT, "https://s3.example:9000")];
    assert_eq!(enabled(&storage), [backup_to("<bucket>.s3.example")]);
    storage.push((ENV_S3_PATH_STYLE, "true"));
    assert_eq!(enabled(&storage), [backup_to("s3.example")]);

    let models = tempfile::tempdir().expect("a directory");
    let sha = "0".repeat(64);
    let local = [
        ("AICORTEX_EMBED_MODEL", "static-fixture"),
        ("AICORTEX_EMBED_DIMS", "2"),
        ("AICORTEX_EMBED_MODELS_DIR", models.path().to_str().unwrap()),
        ("AICORTEX_EMBED_WEIGHTS_FILE", "model.safetensors"),
        ("AICORTEX_EMBED_WEIGHTS_URL", "https://weights.example/m"),
        ("AICORTEX_EMBED_WEIGHTS_SHA256", &sha),
        ("AICORTEX_EMBED_TOKENIZER_FILE", "tokenizer.json"),
        ("AICORTEX_EMBED_TOKENIZER_URL", "https://weights.example/t"),
        ("AICORTEX_EMBED_TOKENIZER_SHA256", &sha),
    ];
    assert_eq!(
        enabled(&local),
        [feature("embedding_weights_fetch", "weights.example")]
    );
    for file in ["model.safetensors", "tokenizer.json"] {
        std::fs::write(models.path().join(file), "x").expect("written");
    }
    assert_eq!(enabled(&local), Vec::new(), "present files need no host");
}

/// FR-002 and FR-004: the report is the manifest's ceiling and the enabled
/// features. A feature outside the ceiling fails by name, and so does the storage
/// of a backup, which another command uploads (D-10). B-11: every scope with its state and rows.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr004_the_report_is_the_ceiling_the_features_and_the_capture_state() {
    let fixture = Fixture::migrated().await;
    let store = fixture.handle();
    let now = UnixSeconds::new(1_000);
    let second = Duration::from_secs(20);

    let as_shipped = verdict(&shipped(), &[], &store, now, second).await;
    assert_eq!(as_shipped.outcome, AppOutcome::Pass, "{as_shipped:?}");
    assert_eq!(
        as_shipped.report,
        [
            "ceiling: no egress host; every outbound call is denied",
            "feature: none that needs a host",
            "outbound calls: the running instance counts them (GET /api/v1/status)",
            "query capture is off in every other scope",
        ]
    );

    let remote = enabled(&REMOTE);
    let refused = verdict(&shipped(), &remote, &store, now, second).await;
    assert_eq!(refused.outcome, AppOutcome::Fail, "{refused:?}");
    let named = "outside the egress ceiling: remote_embedding on models.example;";
    assert!(refused.detail.starts_with(named), "{refused:?}");

    let backup = [backup_to("s3.example")];
    let refused = verdict(&shipped(), &backup, &store, now, second).await;
    assert_eq!(refused.outcome, AppOutcome::Fail, "{refused:?}");
    let named = "outside the egress ceiling: backup_upload on s3.example;";
    assert!(refused.detail.starts_with(named), "{refused:?}");
    let declared = parsed(&granting("s3.example", "rahi-backup"));
    let passed = verdict(&declared, &backup, &store, now, second).await;
    assert_eq!(passed.outcome, AppOutcome::Pass, "{passed:?}");

    // More scopes than one read returns, every third with capture off again,
    // each with one row that lives and one that has expired.
    for sql in [
        "INSERT INTO query_capture_setting (scope_id, enabled, retention_days, updated, updated_by)
         WITH RECURSIVE n(i) AS (SELECT 100 UNION ALL SELECT i + 1 FROM n WHERE i < 350)
         SELECT 's' || i, i % 3 <> 0, 30, 1, 'sub-alice' FROM n",
        "INSERT INTO query_capture (scope_id, capture_id, query, filter, captured, expires)
         SELECT scope_id, 'live', 'a private query', '{}', 1, 2000 FROM query_capture_setting
         UNION ALL
         SELECT scope_id, 'old', 'a private query', '{}', 1, 1000 FROM query_capture_setting",
    ] {
        let insert = Statement::with_params(sql, vec![]);
        store.txn(vec![insert]).await.unwrap();
    }
    let host = parsed(&granting("models.example", "embedding"));
    let full = verdict(&host, &remote, &store, now, second).await;
    assert_eq!(full.outcome, AppOutcome::Pass, "{}", full.detail);
    assert_eq!(
        full.detail,
        "1 egress host(s), 1 feature(s) that need one, query capture on in 168 scope(s), 251 held"
    );
    let has = |line: &str| full.report.iter().filter(|at| *at == line).count();
    assert_eq!(has("ceiling: models.example services=embedding"), 1);
    let line = "feature: remote_embedding on models.example, in the ceiling";
    assert_eq!(has(line), 1);
    assert_eq!(has("scope s100: query_capture=on held=1"), 1);
    assert_eq!(has("scope s350: query_capture=on held=1"), 1);
    assert_eq!(has("scope s102: query_capture=off held=1"), 1);
    assert!(!full.report.join("\n").contains("private"));

    let cut = verdict(&host, &remote, &store, now, Duration::ZERO).await;
    assert!(cut.report.last().unwrap().contains("time budget reached"));
    fixture.shutdown().await;
}

/// 076 FR-004: for the storage of a backup the check asks what the chassis will
/// ask, of the service that uploads, and agrees with the chassis's own check.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fr004_076_the_storage_of_a_backup_is_judged_as_the_chassis_does() {
    let fixture = Fixture::migrated().await;
    let store = fixture.handle();
    let sources = sources();
    let (named, address) = ("https://S3.example:9000", "http://10.0.0.7:9000");
    let mut wrong = Vec::new();
    for (endpoint, path_style, granted, service, passes) in [
        (named, "true", "s3.example", "rahi-backup", true),
        (named, "1", "s3.example", "rahi-backup", true),
        (named, "true", "*.example", "rahi-backup", true),
        (named, "true", "cell.s3.example", "rahi-backup", false),
        (named, "true", "*.s3.example", "rahi-backup", false),
        (named, "true", "s3.example", "embedding", false),
        (named, "false", "cell.s3.example", "rahi-backup", true),
        (named, "", "cell.s3.example", "rahi-backup", true),
        (named, "false", "*.s3.example", "rahi-backup", true),
        (named, "false", "*.example", "rahi-backup", true),
        (named, "false", "s3.example", "rahi-backup", false),
        (named, "false", "others3.example", "rahi-backup", false),
        (named, "false", "cell.s3.example", "embedding", false),
        (address, "true", "10.0.0.7", "rahi-backup", true),
        (address, "false", "10.0.0.7", "rahi-backup", false),
        (address, "false", "*.0.0.7", "rahi-backup", false),
    ] {
        let case = format!("{endpoint} path_style={path_style:?} {granted} for {service}");
        let data = tempfile::tempdir().expect("a directory");
        let env = environment(&[
            ("RAHI_PUBLIC_URL", "http://localhost:8460"),
            ("RAHI_DATA_DIR", data.path().to_str().unwrap()),
            (ENV_S3_ENDPOINT, endpoint),
            (ENV_S3_PATH_STYLE, path_style),
        ]);
        let text = granting(granted, service);
        let now = UnixSeconds::new(1_000);
        let budget = Duration::from_secs(20);
        let ours = match judged_features(&env, &sources) {
            Ok(features) => verdict(&parsed(&text), &features, &store, now, budget).await,
            Err(detail) => AppVerdict::fail(detail),
        };
        if (ours.outcome == AppOutcome::Pass) != passes {
            wrong.push(format!("{case}: {ours:?}"));
        }
        // An address that cannot carry a bucket is refused by name.
        if endpoint == address && path_style == "false" {
            assert!(ours.detail.contains(ENV_S3_PATH_STYLE), "{case}: {ours:?}");
        } else {
            let line = format!("ceiling: {granted} services={service}");
            assert!(ours.report.contains(&line), "{case}: {ours:?}");
        }
        let chassis = rahi_ops::preflight::run(&env, &text).await;
        let chassis = &chassis.check("backup_egress").expect("the check").verdict;
        if matches!(chassis, Verdict::Pass(_)) != passes {
            wrong.push(format!("{case}: the chassis says {chassis:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    fixture.shutdown().await;
}
