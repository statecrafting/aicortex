//! The service that publishes what the writes staged (spec 012 D-13), and those that
//! wake the recipients of coordination requests (spec 045 D-36).

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::net::{SocketAddr, TcpListener};
use std::time::{Duration, Instant};

use aicortex::Aicortex;
use aicortex::coordination_service::{tell, wake};
use aicortex::notification_service::{BATCH, Pass, Waiting, pass, verdict, work};
use aicortex_api::Events;
use rahi_cli::{AppOutcome, Cell};
use rahi_store::{
    EncKey, EncKeys, Envelope, Listen, Notify, Outbox, Statement, Store, StoreConfig, StoreHandle,
    StoreSecrets, TxnBuilder,
};
use rahi_types::{Revision, Sub};
use tokio::sync::watch;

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

fn notice(number: usize) -> Envelope {
    let revision = Revision::new(u64::try_from(number).unwrap());
    let scope = Some("scope-a".to_owned());
    Envelope::new("memory", scope, format!("m-{number}"), revision)
}

async fn stage(store: &StoreHandle, numbers: std::ops::Range<usize>) {
    let mut txn = TxnBuilder::new();
    for number in numbers {
        Outbox::stage(&mut txn, &notice(number));
    }
    store.txn(txn.into_statements()).await.unwrap();
}

/// What was published up to now, by name. Publishing puts it here before `pass`
/// returns.
async fn heard(listener: &mut Listen) -> Vec<String> {
    let mut names = Vec::new();
    while let Ok(Some(notice)) =
        tokio::time::timeout(Duration::from_millis(50), listener.recv()).await
    {
        names.push(notice.name);
    }
    names
}

fn names(numbers: std::ops::Range<usize>) -> Vec<String> {
    numbers.map(|number| notice(number).name).collect()
}

const NOTHING: Pass = Pass {
    failed: false,
    left: Waiting {
        count: 0,
        first: None,
    },
};

/// Whatever piled up goes in one pass, in its order and once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pass_publishes_everything_that_waits_once_and_in_order() {
    let node = Fixture::migrated().await;
    let store = node.handle();
    let mut listener = Notify::new(store.clone()).listen();
    let all = 2 * BATCH + 1;
    stage(&store, 0..all).await;
    let told = verdict(&store).await;
    assert_eq!(told.outcome, AppOutcome::Pass);
    assert_eq!(told.detail, format!("{all} waiting"));

    assert_eq!(pass(&store).await.unwrap(), NOTHING);
    assert_eq!(heard(&mut listener).await, names(0..all));
    assert_eq!(pass(&store).await.unwrap(), NOTHING);
    assert_eq!(heard(&mut listener).await, names(0..0));
    assert_eq!(verdict(&store).await.detail, "0 waiting");
    node.shutdown().await;
}

/// A pass that ends between publishing and removing loses nothing: the notices stay
/// and the next pass publishes them again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn notices_that_were_not_removed_are_published_again() {
    let node = Fixture::migrated().await;
    let store = node.handle();
    let mut listener = Notify::new(store.clone()).listen();
    stage(&store, 0..3).await;
    let keep = "CREATE TRIGGER keep BEFORE DELETE ON outbox
                BEGIN SELECT RAISE(ABORT, 'not now'); END";
    store.execute(keep, vec![]).await.unwrap();
    for _ in 0..2 {
        let done = pass(&store).await.unwrap();
        assert!(done.failed);
        assert_eq!((done.left.count, done.left.first), (3, Some(1)));
        assert_eq!(heard(&mut listener).await, names(0..3));
    }
    store.execute("DROP TRIGGER keep", vec![]).await.unwrap();
    assert_eq!(pass(&store).await.unwrap(), NOTHING);
    assert_eq!(heard(&mut listener).await, names(0..3));
    node.shutdown().await;
}

/// A notice that cannot be published fails the pass, and it stays, with those after
/// it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_notice_that_cannot_be_published_stays() {
    let node = Fixture::migrated().await;
    let store = node.handle();
    let bad = "INSERT INTO outbox (kind, name, revision) VALUES ('memory', 'bad', -1)";
    store.execute(bad, vec![]).await.unwrap();
    stage(&store, 0..2).await;
    let done = pass(&store).await.unwrap();
    assert!(done.failed);
    assert_eq!((done.left.count, done.left.first), (3, Some(1)));

    let mend = "UPDATE outbox SET revision = 1 WHERE name = 'bad'";
    store.execute(mend, vec![]).await.unwrap();
    assert_eq!(pass(&store).await.unwrap(), NOTHING);
    node.shutdown().await;
}

async fn emptied(store: &StoreHandle, within: Duration) {
    let deadline = Instant::now() + within;
    while Waiting::read(store).await.unwrap().count > 0 {
        assert!(Instant::now() < deadline, "the notices were never taken");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The service makes a pass when it starts, takes what comes later long before a
/// minute is over, and ends when it is told to.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_service_takes_what_piled_up_and_stops() {
    let node = Fixture::migrated().await;
    let store = node.handle();
    stage(&store, 0..3).await;
    let (stop, stopped) = watch::channel(false);
    let service = tokio::spawn(work(store.clone(), move || {
        let mut stopped = stopped.clone();
        async move {
            let _ = stopped.wait_for(|stop| *stop).await;
        }
    }));
    emptied(&store, Duration::from_secs(30)).await;
    stage(&store, 3..5).await;
    emptied(&store, Duration::from_secs(30)).await;
    stop.send(true).unwrap();
    service.await.unwrap().unwrap();
    node.shutdown().await;
}

/// A delivery that is due is woken for by the service, the drain publishes that, and
/// the owner of the scope gets one event that names the scope and nothing else.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_due_delivery_becomes_an_event_for_the_owner_of_its_scope() {
    let node = Fixture::migrated().await;
    let store = node.handle();
    let rows = [
        "INSERT INTO scope (scope_id, owner, kind, key, created)
         VALUES ('one', 'sub-one', 'project', 'secret-plan', 7)",
        "INSERT INTO coordination_head (scope_id, epoch, seq) VALUES ('one', 'first', 3)",
        "INSERT INTO coordination_request (scope_id, request_id, revision, version, conversation,
             created_by, work, stopped, content, created, changed)
         VALUES ('one', 'secret-request', 1, 1, 'talk', 'sub-one', 'open', 0, '{}', 1, 1)",
        "INSERT INTO coordination_delivery (scope_id, request_id, revision, recipient, repository,
             state, changed, due) VALUES ('one', 'secret-request', 1, 0, 'site', 'pending', 1, 1)",
    ];
    store.txn(rows.map(Statement::new).to_vec()).await.unwrap();
    // A notice of another kind is not for this service, and neither is one of nobody.
    stage(&store, 0..1).await;
    let mut txn = TxnBuilder::new();
    let nobody = Envelope::new("coordination", None, "two", Revision::new(1));
    Outbox::stage(&mut txn, &nobody);
    store.txn(txn.into_statements()).await.unwrap();

    let (stop, stopped) = watch::channel(false);
    let until = move || {
        let mut stopped = stopped.clone();
        async move {
            let _ = stopped.wait_for(|stop| *stop).await;
        }
    };
    let bus = Events::new();
    let mut told = bus.subscribe();
    let listener = Notify::new(store.clone()).listen();
    let waking = tokio::spawn(wake(store.clone(), until.clone()));
    let telling = tokio::spawn(tell(listener, bus, until));
    let deadline = Instant::now() + Duration::from_secs(30);
    while Waiting::read(&store).await.unwrap().count < 3 {
        assert!(Instant::now() < deadline, "nobody was woken");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(pass(&store).await.unwrap(), NOTHING);
    let event = tokio::time::timeout(Duration::from_secs(10), told.recv());
    let event = event.await.expect("an event in time").unwrap();
    assert_eq!(
        (event.owner, event.name),
        (Sub::new("sub-one"), "coordination")
    );
    let data = serde_json::to_string(&event.data).unwrap();
    assert_eq!(data, r#"{"scope":"one","state":"changed"}"#);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        told.try_recv().is_err(),
        "one event, and none of the others"
    );

    stop.send(true).unwrap();
    waking.await.unwrap().unwrap();
    telling.await.unwrap().unwrap();
    node.shutdown().await;
}
