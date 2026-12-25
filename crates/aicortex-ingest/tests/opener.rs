//! A runner without the grant opens nothing (spec 065 B-5, D-16).
#![allow(clippy::unwrap_used)]

mod common;

use std::sync::Arc;

use aicortex_ingest::{IngestPolicy, Registry, Runner};
use aicortex_store::{
    CredentialAccount, CredentialError, CredentialLabel, CredentialRepo, OpenerGrant, ScopeId,
    SealingKey, SourceSecret,
};
use aicortex_types::SourceSystem;
use rahi_store::Value;
use rahi_types::UnixSeconds;

/// The stored credential, its key and its run are all in order, so the grant is
/// the only thing between the two runners.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d16_a_runner_without_the_grant_fails_closed() {
    let node = common::node().await;
    let store = node.handle();
    let alice = common::scope("alice");
    let mail = SourceSystem::new("mail").unwrap();
    let label = CredentialLabel::new("home").unwrap();
    let key = SealingKey::derive(&[1; 32]).unwrap();
    let secret = SourceSecret::new(b"not a real one".to_vec()).unwrap();
    let account = CredentialAccount {
        scope: &alice,
        source: &mail,
        label: &label,
    };
    let now = UnixSeconds::new(1);
    CredentialRepo::put(&store, &account, &secret, &key, &alice.owner, now)
        .await
        .unwrap();
    node.exec(
        "INSERT INTO ingest_run
             (run_id, scope_id, source_id, started_by, state, item_budget, rate_per_second,
              started, touched)
         VALUES ('run', ?1, 'mail', ?2, 'running', 1, 1, 1, 1)",
        vec![
            Value::from(&ScopeId::of(&alice)),
            Value::from(alice.owner.as_str()),
        ],
    )
    .await;

    let without = Runner::new(Arc::new(Registry::new()), None, IngestPolicy::default());
    for run in ["run", "no such run"] {
        let refused = without.run_opener(&store, run).await.unwrap_err();
        assert_eq!(refused, CredentialError::NoGrant);
        assert_eq!(refused.code(), "credential_no_grant");
    }

    let grant = Box::leak(Box::new(OpenerGrant::take().unwrap()));
    let with = without.with_opener_grant(grant);
    let opener = with.run_opener(&store, "run").await.unwrap();
    let opened = CredentialRepo::open(&store, &opener, &label, &key).await;
    assert_eq!(opened.unwrap().unwrap().expose(), b"not a real one");
    node.shutdown().await;
}
