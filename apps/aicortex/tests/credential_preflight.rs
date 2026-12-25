//! The source credential check of `aicortex preflight` (spec 065 AC-3).
//!
//! Every key here is one byte repeated, so none can be mistaken for a real one.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use std::collections::BTreeMap;
use std::time::Duration;

use aicortex::credential_key::{self, KeyState};
use aicortex_store::{ReadStore, SealingKey};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use rahi_cli::{AppOutcome, AppVerdict};
use rahi_kernel::Manifest;
use rahi_store::Value;
use rahi_types::Error;
use serde::de::DeserializeOwned;

const BUDGET: Duration = Duration::from_secs(30);
const KEK: &str = "AICORTEX_CREDENTIAL_KEK";
const PREVIOUS: &str = "AICORTEX_CREDENTIAL_KEK_PREVIOUS";

/// A store holding this many credentials under each key.
struct Held(Vec<(u8, u64)>);

impl Held {
    /// One scope holds them all, and the walk asks for the scopes after it.
    fn rows<T: DeserializeOwned>(&self, sql: &str, values: &[Value]) -> Vec<T> {
        let rows = if sql.contains("FROM scope ") {
            let first = values.first() == Some(&Value::from(""));
            let scope = serde_json::json!({"scope_id": "only"});
            if first { vec![scope] } else { Vec::new() }
        } else {
            let row = |(byte, count): &(u8, u64)| {
                let key = SealingKey::derive(&[*byte; 32]).unwrap();
                serde_json::json!({"key_id": key.id(), "count": count})
            };
            self.0.iter().map(row).collect()
        };
        rows.into_iter()
            .map(|row| serde_json::from_value(row).unwrap())
            .collect()
    }
}

impl ReadStore for Held {
    async fn query<T: DeserializeOwned + Send + 'static>(
        &self,
        sql: &'static str,
        values: Vec<Value>,
    ) -> Result<Vec<T>, Error> {
        Ok(self.rows(sql, &values))
    }

    async fn query_consistent<T: DeserializeOwned + Send + 'static>(
        &self,
        sql: &'static str,
        values: Vec<Value>,
    ) -> Result<Vec<T>, Error> {
        Ok(self.rows(sql, &values))
    }
}

fn kek(byte: u8) -> String {
    STANDARD.encode([byte; 32])
}

async fn verdict(env: &[(&str, String)], held: &[(u8, u64)]) -> AppVerdict {
    within(BUDGET, env, held).await
}

async fn within(budget: Duration, env: &[(&str, String)], held: &[(u8, u64)]) -> AppVerdict {
    let env: BTreeMap<String, String> = env
        .iter()
        .map(|(name, value)| ((*name).to_owned(), value.clone()))
        .collect();
    let manifest = Manifest::parse(include_str!("../manifest.toml")).unwrap();
    credential_key::verdict(&env, &manifest, &Held(held.to_vec()), budget).await
}

#[tokio::test]
async fn ac3_the_check_says_whether_the_key_is_set_and_what_another_key_seals() {
    let none = verdict(&[], &[]).await;
    assert_eq!(none.outcome, AppOutcome::Pass, "{none:?}");
    assert!(
        none.detail.contains("credential_kek is not set"),
        "{none:?}"
    );
    // 065 D-22: only storing one and using it need the key.
    assert!(
        none.detail
            .contains("can be listed and deleted, but not stored or used"),
        "{none:?}"
    );

    let stranded = verdict(&[], &[(1, 2)]).await;
    assert_eq!(stranded.outcome, AppOutcome::Warn, "{stranded:?}");
    assert!(
        stranded.detail.contains("2 credential(s) are held"),
        "{stranded:?}"
    );

    let current = verdict(&[(KEK, kek(1))], &[(1, 2)]).await;
    assert_eq!(current.outcome, AppOutcome::Pass, "{current:?}");
    assert!(current.detail.contains("0 of 2"), "{current:?}");

    let rotating = [(KEK, kek(2)), (PREVIOUS, kek(1))];
    let partway = verdict(&rotating, &[(1, 3), (2, 4), (9, 1)]).await;
    assert_eq!(partway.outcome, AppOutcome::Warn, "{partway:?}");
    assert!(partway.detail.contains("4 of 8"), "{partway:?}");
    assert_eq!(
        partway.report,
        ["sealed under credential_kek_previous: 3".to_owned()]
    );
}

/// A count that ran out of time is a lower bound, so it never passes, with or
/// without a key, and the check says that it is partial.
#[tokio::test]
async fn ac3_a_partial_count_never_passes() {
    for env in [Vec::new(), vec![(KEK, kek(1))]] {
        let partial = within(Duration::ZERO, &env, &[(1, 2)]).await;
        assert_eq!(partial.outcome, AppOutcome::Warn, "{partial:?}");
        assert!(partial.detail.contains("count is partial"), "{partial:?}");
    }
    let bad = within(Duration::ZERO, &[(KEK, "short".to_owned())], &[]).await;
    assert_eq!(bad.outcome, AppOutcome::Fail, "{bad:?}");
    assert_eq!(
        bad.report,
        ["source credentials held: at least 0".to_owned()]
    );
}

/// A value that is not a key fails the check, which names the secret and
/// nothing about the value (D-17).
#[tokio::test]
async fn d17_a_malformed_key_fails_the_check_and_is_never_absent() {
    let long = STANDARD.encode([7; 33]);
    let not_base64 = "!".repeat(long.len());
    for bad in ["", "short", &not_base64, &long] {
        for (name, secret, other) in [
            (KEK, "credential_kek", PREVIOUS),
            (PREVIOUS, "credential_kek_previous", KEK),
        ] {
            let env = [(name, bad.to_owned()), (other, kek(1))];
            let verdict = verdict(&env, &[(1, 1)]).await;
            assert_eq!(verdict.outcome, AppOutcome::Fail, "{verdict:?}");
            assert_eq!(
                verdict.detail,
                format!("{secret} is set and is not 32 bytes in base64")
            );
            assert_eq!(verdict.report, ["source credentials held: 1".to_owned()]);

            let env = BTreeMap::from([(name.to_owned(), bad.to_owned())]);
            assert!(matches!(KeyState::read(&env, secret), KeyState::Malformed));
        }
    }
}

#[tokio::test]
async fn a_manifest_that_does_not_grant_the_secrets_fails_the_check() {
    let text = include_str!("../manifest.toml").replace(
        "capabilities = [\"credential-kek\", \"credential-kek-previous\"]",
        "capabilities = [\"credential-kek\"]",
    );
    let manifest = Manifest::parse(&text).unwrap();
    let env = BTreeMap::<String, String>::new();
    let verdict = credential_key::verdict(&env, &manifest, &Held(Vec::new()), BUDGET).await;
    assert_eq!(verdict.outcome, AppOutcome::Fail);
    assert_eq!(
        verdict.detail,
        "capability secret.read on credential_kek_previous for service credentials is not in \
         the manifest ceiling"
    );
}
