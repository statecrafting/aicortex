//! The key that source credentials are sealed under, and its preflight check
//! (spec 065 B-3, AC-3).
//!
//! The deployment holds the key. This module says whether a usable one is set;
//! it never stores, prints or replaces it, and it opens no credential.

#![forbid(unsafe_code)]

use std::time::Duration;

use aicortex_store::{CredentialRepo, ReadStore, SealingKey};
use rahi_cli::{AppCheck, AppVerdict, PreflightContext};
use rahi_kernel::{CapabilityKind, Manifest, ServiceName};
use rahi_types::EnvReader;

use crate::embedding_preflight::ViewStore;

/// The check's name; the chassis prints it as `app.credentials`.
pub const CHECK_NAME: &str = "credentials";

/// How long the count may take; the chassis bounds one check at five seconds,
/// so it reports a partial figure rather than being cut off.
const READ_BUDGET: Duration = Duration::from_secs(3);

/// The manifest service that may read the two secrets.
pub const CREDENTIAL_SERVICE: &str = "credentials";

/// The secret that holds the key-encryption key (B-3).
pub const CREDENTIAL_KEK: &str = "credential_kek";

/// The secret that holds the key it replaced, during a rotation (B-8).
pub const CREDENTIAL_KEK_PREVIOUS: &str = "credential_kek_previous";

/// The variable a deployment sets for one of the two secrets.
#[must_use]
pub fn variable(secret: &str) -> Option<&'static str> {
    match secret {
        CREDENTIAL_KEK => Some("AICORTEX_CREDENTIAL_KEK"),
        CREDENTIAL_KEK_PREVIOUS => Some("AICORTEX_CREDENTIAL_KEK_PREVIOUS"),
        _ => None,
    }
}

/// What a deployment set for one secret.
#[derive(Debug)]
pub enum KeyState {
    /// Nothing.
    Absent,
    /// A value that is not a key. It is never treated as absent, so nothing
    /// can be sealed or opened as if no key had been meant.
    Malformed,
    /// A key.
    Ready(Box<SealingKey>),
}

impl KeyState {
    /// Read one of the two secrets from its variable.
    pub fn read<E: EnvReader + ?Sized>(env: &E, secret: &str) -> Self {
        let value = variable(secret).and_then(|name| env.get(name));
        value.map_or(Self::Absent, |text| {
            SealingKey::from_base64(&text).map_or(Self::Malformed, |key| Self::Ready(Box::new(key)))
        })
    }
}

/// The check the cell declares.
#[must_use]
pub fn check() -> AppCheck {
    AppCheck::new(CHECK_NAME, |context: PreflightContext| async move {
        let store = ViewStore::new(context.store().clone());
        verdict(context.env(), context.manifest(), &store, READ_BUDGET).await
    })
}

/// The check's verdict: whether the key is present, and how many credentials
/// are sealed under another one (AC-3).
pub async fn verdict<E: EnvReader + Sync + ?Sized>(
    env: &E,
    manifest: &Manifest,
    store: &impl ReadStore,
    budget: Duration,
) -> AppVerdict {
    let Ok(service) = ServiceName::parse(CREDENTIAL_SERVICE) else {
        return AppVerdict::fail("the credentials service name is not well formed");
    };
    for secret in [CREDENTIAL_KEK, CREDENTIAL_KEK_PREVIOUS] {
        if !manifest.covers(&service, CapabilityKind::SecretRead, secret) {
            return AppVerdict::capability_missing(&service, CapabilityKind::SecretRead, secret);
        }
    }
    let counts = match CredentialRepo::counts_by_key(store, budget).await {
        Ok(counts) => counts,
        Err(error) => {
            return AppVerdict::fail(format!("cannot count source credentials: {error}"));
        }
    };
    let total: u64 = counts.by_key.values().sum();
    // A count that ran out of time is a lower bound, so it never passes.
    let (bound, note) = if counts.complete {
        ("", "")
    } else {
        ("at least ", "the count is partial; ")
    };
    let under = |key: &SealingKey| counts.by_key.get(key.id()).copied().unwrap_or(0);
    let current = KeyState::read(env, CREDENTIAL_KEK);
    let previous = KeyState::read(env, CREDENTIAL_KEK_PREVIOUS);
    for (secret, state) in [
        (CREDENTIAL_KEK, &current),
        (CREDENTIAL_KEK_PREVIOUS, &previous),
    ] {
        if matches!(state, KeyState::Malformed) {
            return AppVerdict::fail(format!("{secret} is set and is not 32 bytes in base64"))
                .with_report([format!("source credentials held: {bound}{total}")]);
        }
    }
    let KeyState::Ready(key) = current else {
        let detail = format!("{CREDENTIAL_KEK} is not set, so source credentials are unavailable");
        let expected = total > 0 || matches!(previous, KeyState::Ready(_));
        return if expected || !counts.complete {
            AppVerdict::warn(format!(
                "{note}{detail}; {bound}{total} credential(s) are held"
            ))
        } else {
            AppVerdict::pass(detail)
        };
    };
    let other = total.saturating_sub(under(&key));
    let detail = format!(
        "{note}{CREDENTIAL_KEK} is set; {other} of {total} credential(s) are sealed under another key"
    );
    let verdict = if other > 0 || !counts.complete {
        AppVerdict::warn(detail)
    } else {
        AppVerdict::pass(detail)
    };
    match previous {
        KeyState::Ready(previous) if previous.id() != key.id() => verdict.with_report([format!(
            "sealed under {CREDENTIAL_KEK_PREVIOUS}: {}",
            under(&previous)
        )]),
        _ => verdict,
    }
}
