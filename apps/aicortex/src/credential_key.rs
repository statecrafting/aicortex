//! The key that source credentials are sealed under, its preflight check, and
//! the reseal at boot (spec 065 B-3, B-8, AC-3).
//!
//! The deployment holds the key. This module says whether a usable one is set
//! and never stores or prints it. When the deployment replaced it, the service
//! here seals the credentials again under the new one.

#![forbid(unsafe_code)]

use std::{collections::BTreeMap, future::Future, sync::Arc, sync::OnceLock, time::Duration};

use aicortex_api::credentials::{KeyError, KeyReader};
use aicortex_embed::unix_now;
use aicortex_store::credential_repo::MAX_RESEAL_BATCH;
use aicortex_store::{CredentialRepo, ReadStore, Resealed, SealingKey};
use prometheus::{IntCounter, IntGauge, Registry};
use rahi_cli::{AppCheck, AppVerdict, ManagedService, PreflightContext, ServiceShutdown};
use rahi_edge::AppState;
use rahi_kernel::{CapabilityKind, Governed, Manifest, Secrets, ServiceName};
use rahi_types::{EnvReader, Error, Result, Sub, UnixSeconds};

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
        Self::of(variable(secret).and_then(|name| env.get(name)))
    }

    fn of(value: Option<String>) -> Self {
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
        let detail = format!(
            "{CREDENTIAL_KEK} is not set, so source credentials can be listed and deleted, but not stored or used"
        );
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

/// The managed service that reseals at boot.
pub const WORKER_NAME: &str = "credential-reseal";

/// Who the Decisions of a reseal name: no person asked for it.
const ACTOR: &str = "aicortex-credentials";

/// How long a failed pass waits before the next.
const RETRY: Duration = Duration::from_secs(60);

#[derive(Clone)]
struct Metrics {
    resealed: IntCounter,
    unopened: IntGauge,
    errors: IntCounter,
}

fn metrics(registry: Option<&Registry>) -> Result<Metrics> {
    static METRICS: OnceLock<Metrics> = OnceLock::new();
    let metrics = if let Some(metrics) = METRICS.get() {
        metrics
    } else {
        let invalid = |_| Error::Config("invalid credential metric".to_owned());
        let resealed = IntCounter::new(
            "aicortex_credentials_resealed_total",
            "Source credentials sealed again under a new key",
        )
        .map_err(invalid)?;
        let unopened = IntGauge::new(
            "aicortex_credentials_unopened",
            "Source credentials the previous key could not open in the last reseal",
        )
        .map_err(invalid)?;
        let errors = IntCounter::new(
            "aicortex_credential_reseal_errors_total",
            "Reseal passes that failed and are retried",
        )
        .map_err(invalid)?;
        METRICS.get_or_init(|| Metrics {
            resealed,
            unopened,
            errors,
        })
    };
    if let Some(registry) = registry {
        let _ = registry.register(Box::new(metrics.resealed.clone()));
        let _ = registry.register(Box::new(metrics.unopened.clone()));
        let _ = registry.register(Box::new(metrics.errors.clone()));
    }
    Ok(metrics.clone())
}

/// The two secrets as the deployment set them, for the governed read.
#[must_use]
pub fn secrets(env: BTreeMap<String, String>) -> Secrets {
    Secrets::new(Arc::new(move |name: &str| {
        variable(name).and_then(|variable| env.get(variable).cloned())
    }))
}

/// Read one of the two secrets through the kernel (B-3).
///
/// # Errors
///
/// The kernel's denial, or its failure to decide.
pub async fn governed(state: &AppState, secrets: &Secrets, secret: &str) -> Result<KeyState> {
    let facade = Governed::new(
        state.kernel(),
        CREDENTIAL_SERVICE,
        CapabilityKind::SecretRead,
        secret,
        secrets.clone(),
    )?;
    match facade.read(&Sub::new(ACTOR)).await {
        Ok(text) => Ok(KeyState::of(Some(text))),
        Err(Error::NotFound(_)) => Ok(KeyState::Absent),
        Err(error) => Err(error),
    }
}

/// The key the credential routes seal under, read anew for each request so that
/// no copy of it is kept (B-3). Absent and malformed stay two states (D-17).
#[must_use]
pub fn reader(env: BTreeMap<String, String>) -> KeyReader {
    let secrets = secrets(env);
    Arc::new(move |state| {
        let secrets = secrets.clone();
        Box::pin(async move {
            match governed(&state, &secrets, CREDENTIAL_KEK).await {
                Ok(KeyState::Ready(key)) => Ok(*key),
                Ok(KeyState::Absent) => Err(KeyError::Absent),
                Ok(KeyState::Malformed) => Err(KeyError::Malformed),
                Err(error) => Err(KeyError::Failed(error)),
            }
        })
    })
}

/// Reseal what the previous key still seals, when the deployment set both keys
/// (B-8). With either one absent or malformed nothing is touched.
///
/// # Errors
///
/// The kernel's or the store's. Batches already committed stay committed, and
/// the next call goes on from there.
pub async fn reseal_once(
    state: &AppState,
    secrets: &Secrets,
    now: UnixSeconds,
) -> Result<Resealed> {
    let current = governed(state, secrets, CREDENTIAL_KEK).await?;
    let previous = governed(state, secrets, CREDENTIAL_KEK_PREVIOUS).await?;
    let (KeyState::Ready(current), KeyState::Ready(previous)) = (current, previous) else {
        return Ok(Resealed::default());
    };
    let (store, by) = (state.store(), Sub::new(ACTOR));
    CredentialRepo::reseal(store, &current, &previous, MAX_RESEAL_BATCH, &by, now).await
}

/// Compose the reseal with the chassis stop signal.
///
/// # Errors
///
/// Invalid metric configuration.
pub fn compose(
    state: &AppState,
    shutdown: &ServiceShutdown,
    env: BTreeMap<String, String>,
) -> Result<Vec<ManagedService>> {
    let obs = rahi_edge::obs::current();
    metrics(obs.as_ref().map(|obs| obs.metrics().registry()))?;
    let signal = shutdown.clone();
    let stop = move || {
        let signal = signal.clone();
        async move { signal.cancelled().await }
    };
    let work = work(state.clone(), secrets(env), stop);
    Ok(vec![ManagedService::new(WORKER_NAME, work)])
}

/// Reseal once, retrying a pass that failed, then wait for the stop: the
/// chassis takes a service that returns earlier as a failure.
///
/// # Errors
///
/// Invalid metric configuration. A failed pass is counted, not returned.
pub async fn work<S, Fut>(state: AppState, secrets: Secrets, stop: S) -> Result<()>
where
    S: Fn() -> Fut,
    Fut: Future<Output = ()>,
{
    let metrics = metrics(None)?;
    loop {
        let result = tokio::select! {
            biased;
            () = stop() => return Ok(()),
            result = reseal_once(&state, &secrets, unix_now()) => result,
        };
        if let Ok(report) = result {
            metrics.resealed.inc_by(report.resealed);
            let unopened = i64::try_from(report.tampered).unwrap_or(i64::MAX);
            metrics.unopened.set(unopened);
            stop().await;
            return Ok(());
        }
        metrics.errors.inc();
        tokio::select! {
            biased;
            () = stop() => return Ok(()),
            () = tokio::time::sleep(RETRY) => {}
        }
    }
}
