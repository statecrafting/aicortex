//! What this cell reaches, for `GET /status` and `aicortex preflight` (spec 041
//! B-7, B-11): the enabled features that need a host, the calls made to each
//! host, and the preflight check, printed as `app.egress`.
//!
//! The check writes nothing and opens no socket. It lists the ceiling of the
//! manifest, holds each feature's hosts to it, and says per scope whether
//! queries are kept.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use aicortex_api::status::{self, ANY_BUCKET, Feature, Reach};
use aicortex_embed::{EmbeddingConfig, unix_now};
use aicortex_ingest::Registry;
use aicortex_store::{QueryCaptureRepo, ReadStore};
use rahi_cli::{AppCheck, AppVerdict, PreflightContext};
use rahi_kernel::{Manifest, Permit};
use rahi_ops::backup::{ENV_S3_ENDPOINT, ENV_S3_PATH_STYLE};
use rahi_ops::backup_egress;
use rahi_types::{EnvReader, Error, UnixSeconds};

use crate::embedding_preflight::{ViewStore, absent_artifacts};
use crate::ingest_surface;

/// The check's name; the chassis prints it as `app.egress`.
pub const CHECK_NAME: &str = "egress";

/// How long the store walk may take; the chassis bounds one check at five
/// seconds, so the walk reports a partial figure rather than being cut off.
const READ_BUDGET: Duration = Duration::from_secs(3);

/// Scopes per read of the walk.
const SCOPE_PAGE: u32 = 200;

/// The object storage of `aicortex backup` (041 B-5). That command uploads, and
/// the running instance does not, so this check is where a host outside the
/// ceiling is found (041 D-10).
pub const BACKUP_FEATURE: &str = "backup_upload";

static CALLS: Mutex<BTreeMap<String, u64>> = Mutex::new(BTreeMap::new());

/// Count one call to the host of `permit`, before it is made: one that fails has
/// still left.
///
/// It takes the permit and no name, so a counted host is one that a setting names
/// and the manifest admits, never one from a request or a redirect. The host is a
/// label on `/metrics` (043 B-5).
///
/// Every request of this product is sent from a file that `tests/cell.rs` names
/// as an egress site, and that test holds each of them to this count. No remote
/// embedding call is among them: this build links no transport for one, so such
/// a call fails before it reaches a socket (015 B-6).
pub(crate) fn count_call(permit: &Permit) {
    let mut calls = CALLS.lock().unwrap_or_else(PoisonError::into_inner);
    let count = calls.entry(permit.host().to_owned()).or_default();
    *count = count.saturating_add(1);
}

/// The calls made to each host since the process started.
#[must_use]
pub fn calls() -> BTreeMap<String, u64> {
    CALLS.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// The enabled optional features that need a host (B-3).
///
/// # Errors
///
/// [`Error::Config`] for an embedding configuration that cannot be read.
pub fn features(env: &dyn EnvReader, registry: &Registry) -> Result<Vec<Feature>, Error> {
    let mut features = Vec::new();
    let config = EmbeddingConfig::from_env(env)?;
    if let EmbeddingConfig::Remote(remote) = &config {
        features.push(Feature {
            name: "remote_embedding".to_owned(),
            hosts: vec![host_of(&remote.endpoint)],
            service: None,
        });
    }
    let mut hosts: Vec<String> = absent_artifacts(&config)
        .iter()
        .map(|artifact| host_of(&artifact.url))
        .collect();
    hosts.dedup();
    if !hosts.is_empty() {
        features.push(Feature {
            name: "embedding_weights_fetch".to_owned(),
            hosts,
            service: None,
        });
    }
    if let Some(endpoint) = backup_endpoint(env) {
        // An endpoint that the chassis cannot use is still shown, and
        // `judged_features` says what is wrong with it.
        let host = backup_host(env).ok().flatten();
        features.push(Feature {
            name: BACKUP_FEATURE.to_owned(),
            hosts: vec![host.unwrap_or_else(|| format!("{ANY_BUCKET}.{}", host_of(&endpoint)))],
            service: Some(backup_egress::SERVICE.to_owned()),
        });
    }
    for source in registry.describe() {
        if !source.hosts.is_empty() {
            features.push(Feature {
                name: format!("source:{}", source.id),
                hosts: source.hosts,
                service: None,
            });
        }
    }
    Ok(features)
}

fn backup_endpoint(env: &dyn EnvReader) -> Option<String> {
    env.get(ENV_S3_ENDPOINT).filter(|value| !value.is_empty())
}

/// The host that the chassis will ask for when a backup goes to a bucket (076
/// B-4), by the chassis's own function. Without path-style addressing the bucket
/// is its first part, and [`ANY_BUCKET`] stands for it.
///
/// # Errors
///
/// [`Error::Config`] when no bucket can be reached at that endpoint.
pub fn backup_host(env: &dyn EnvReader) -> Result<Option<String>, Error> {
    let Some(endpoint) = backup_endpoint(env) else {
        return Ok(None);
    };
    // The chassis reads the setting so, and keeps its reader to itself.
    let path_style = env
        .get(ENV_S3_PATH_STYLE)
        .is_some_and(|value| value.eq_ignore_ascii_case("true") || value == "1");
    let host = backup_egress::host_for("bucket", &endpoint, path_style)?;
    Ok(Some(match host.strip_prefix("bucket") {
        Some(under) if !path_style => format!("{ANY_BUCKET}{under}"),
        _ => host,
    }))
}

/// The host of a URL, without its credentials and port.
fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit('@').next().unwrap_or_default();
    host.split(':').next().unwrap_or_default().to_owned()
}

/// What the cell hands the API. A configuration that cannot be read ends the
/// boot with its error in the cell's services, before anything listens.
#[must_use]
pub fn reach(env: &dyn EnvReader, registry: &Registry) -> Reach {
    Reach::new(features(env, registry).unwrap_or_default(), calls)
}

/// The check the cell declares.
#[must_use]
pub fn check() -> AppCheck {
    AppCheck::new(CHECK_NAME, |context: PreflightContext| async move {
        let config = match rahi_types::Config::from_env(context.env()) {
            Ok(config) => config,
            Err(error) => return AppVerdict::fail(error.to_string()),
        };
        let staging = std::sync::Arc::new(aicortex_ingest::upload::Staging::new(
            config.data_dir.join("uploads"),
        ));
        let registry = ingest_surface::registry(&staging, context.manifest());
        let features = match judged_features(context.env(), &registry) {
            Ok(features) => features,
            Err(detail) => return AppVerdict::fail(detail),
        };
        let store = ViewStore::new(context.store().clone());
        verdict(
            context.manifest(),
            &features,
            &store,
            unix_now(),
            READ_BUDGET,
        )
        .await
    })
}

/// The features that the check judges.
///
/// # Errors
///
/// The detail of its failure, for a configuration that no manifest can admit.
pub fn judged_features(env: &dyn EnvReader, registry: &Registry) -> Result<Vec<Feature>, String> {
    let features =
        features(env, registry).map_err(|error| format!("embedding configuration: {error}"))?;
    backup_host(env).map_err(|error| format!("{BACKUP_FEATURE}: {error}"))?;
    Ok(features)
}

/// The check's verdict for a manifest, the enabled features, and a store.
pub async fn verdict(
    manifest: &Manifest,
    enabled: &[Feature],
    store: &impl ReadStore,
    now: UnixSeconds,
    budget: Duration,
) -> AppVerdict {
    let ceiling = status::ceiling(manifest);
    let features = status::features(manifest, enabled);
    let mut report = Vec::new();
    for host in &ceiling {
        report.push(format!(
            "ceiling: {} services={}",
            host.host,
            if host.services.is_empty() {
                "none".to_owned()
            } else {
                host.services.join(",")
            }
        ));
    }
    if ceiling.is_empty() {
        report.push("ceiling: no egress host; every outbound call is denied".to_owned());
    }
    let mut outside = Vec::new();
    for feature in &features {
        for host in &feature.hosts {
            let place = if host.in_ceiling { "in" } else { "outside" };
            let line = format!("{} on {}", feature.name, host.host);
            report.push(format!("feature: {line}, {place} the ceiling"));
            if !host.in_ceiling {
                outside.push(line);
            }
        }
    }
    if features.is_empty() {
        report.push("feature: none that needs a host".to_owned());
    }
    report.push("outbound calls: the running instance counts them (GET /api/v1/status)".to_owned());
    let started = Instant::now();
    let (mut after, mut kept, mut held, mut complete) = (String::new(), 0_u64, 0_u64, true);
    loop {
        if started.elapsed() >= budget {
            complete = false;
            break;
        }
        let page = match QueryCaptureRepo::states_after(store, &after, now, SCOPE_PAGE).await {
            Ok(page) => page,
            Err(error) => {
                return AppVerdict::fail(format!("cannot read query capture: {error}"))
                    .with_report(report);
            }
        };
        let Some(last) = page.last() else { break };
        after.clone_from(&last.scope_id);
        for scope in page {
            let state = if scope.enabled { "on" } else { "off" };
            let id = &scope.scope_id;
            report.push(format!(
                "scope {id}: query_capture={state} held={}",
                scope.held
            ));
            kept = kept.saturating_add(u64::from(scope.enabled));
            held = held.saturating_add(scope.held);
        }
    }
    report.push(format!(
        "query capture is off in every other scope{}",
        if complete {
            ""
        } else {
            " read (time budget reached; figures are a lower bound)"
        }
    ));
    let summary = format!(
        "{} egress host(s), {} feature(s) that need one, query capture on in {kept} scope(s), \
         {held} held",
        ceiling.len(),
        features.len()
    );
    let verdict = if outside.is_empty() {
        AppVerdict::pass(summary)
    } else {
        AppVerdict::fail(format!(
            "outside the egress ceiling: {}; {summary}",
            outside.join(", ")
        ))
    };
    verdict.with_report(report)
}

#[cfg(test)]
mod tests {
    use super::host_of;

    #[test]
    fn a_host_is_read_without_what_surrounds_it() {
        for url in [
            "https://api.example",
            "https://api.example:8443/v1/embed",
            "https://user:word@api.example/v1?key=x",
            "https://api.example?x=@other.example",
        ] {
            assert_eq!(host_of(url), "api.example", "{url}");
        }
    }
}
