//! What the cell hands the source adapter framework (spec 030 B-9, D-10).
//!
//! The runner, the registry of sources, and the deployment's intake policy.
//! Import sources share the upload staging owned by the cell.

#![forbid(unsafe_code)]

use std::sync::Arc;

use aicortex_ingest::upload::Staging;
use aicortex_ingest::{INGEST_SERVICE, IngestPolicy, Registry, Runner};
use aicortex_store::OpenerGrant;
use rahi_kernel::{Manifest, ServiceName};
use rahi_types::{EnvReader, Error};

/// The sources this build can run.
#[must_use]
pub fn registry(staging: &Arc<Staging>, manifest: &Manifest) -> Registry {
    let service = ServiceName::parse(INGEST_SERVICE)
        .unwrap_or_else(|_| unreachable!("the ingest service name is valid"));
    let mut registry = Registry::new();
    registry
        .register_imports(staging, manifest, &service)
        .unwrap_or_else(|_| unreachable!("local import sources have unique names and no hosts"));
    registry
}

/// The deployment's intake policy, from its environment.
///
/// # Errors
///
/// [`Error::Config`] for a value that is neither choice of
/// [`IngestPolicy::PUBLIC_ORIGIN_ENV`]: a typo must not decide whether a
/// fetched page is trusted, so `serve` refuses to start on it.
pub fn policy<E: EnvReader + ?Sized>(env: &E) -> Result<IngestPolicy, Error> {
    IngestPolicy::from_env(env)
}

/// The runner the routes drive.
///
/// An unreadable policy falls back to quarantining public sources, the safe
/// side; `serve` has already refused to start on one ([`policy`]), and
/// `aicortex preflight` reports it. `grant` is the process's one right to open
/// source credentials, which the runner keeps (065 B-5);
/// a cell that has none does not start.
#[must_use]
pub fn runner<E: EnvReader + ?Sized>(
    env: &E,
    staging: &Arc<Staging>,
    manifest: &Manifest,
    grant: Option<&'static OpenerGrant>,
) -> Runner {
    let runner = Runner::new(
        Arc::new(registry(staging, manifest)),
        None,
        policy(env).unwrap_or_default(),
    );
    match grant {
        Some(grant) => runner.with_opener_grant(grant),
        None => runner,
    }
}
