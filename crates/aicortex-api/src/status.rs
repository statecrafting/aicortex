//! `GET /status`: what this instance may reach, what it has reached, and whose
//! queries it keeps (spec 041 B-7, B-11).
//!
//! The answer names hosts, features and the caller's own scopes. It holds no
//! memory, no query and nothing of another person's, so nothing here needs
//! 019's envelope.

use std::collections::BTreeMap;
use std::sync::Arc;

use aicortex_store::QueryCaptureRepo;
use aicortex_store::query_capture::CaptureState;
use axum::Json;
use axum::extract::State;
use rahi_kernel::{CapabilityKind, Manifest};
use serde::Serialize;

use crate::capture::now;
use crate::{Api, ApiResult, Caller};

/// How many scopes one answer lists.
pub const MAX_SCOPES: u32 = 500;

/// An optional feature that reaches a host, and is enabled (041 B-3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Feature {
    /// Its name.
    pub name: String,
    /// The hosts it needs. One may start with [`ANY_BUCKET`].
    pub hosts: Vec<String>,
    /// The service whose grants count for it. With none, those of any service do.
    pub service: Option<String>,
}

/// Stands in a host for the name of a bucket, which only the command that
/// uploads knows (076 B-4). No host can hold it.
pub const ANY_BUCKET: &str = "<bucket>";

/// Reads the calls made to each host since the process started.
type Calls = Arc<dyn Fn() -> BTreeMap<String, u64> + Send + Sync>;

/// What the composing app knows of its own reach. The ceiling is not part of
/// it: that is read from the manifest the kernel holds.
#[derive(Clone, Default)]
pub struct Reach {
    features: Arc<[Feature]>,
    calls: Option<Calls>,
}

impl Reach {
    /// An app with these features enabled, whose calls `calls` counts.
    #[must_use]
    pub fn new(
        features: Vec<Feature>,
        calls: impl Fn() -> BTreeMap<String, u64> + Send + Sync + 'static,
    ) -> Self {
        Self {
            features: features.into(),
            calls: Some(Arc::new(calls)),
        }
    }
}

/// One host of the ceiling.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct CeilingHost {
    /// The host, or the pattern of hosts, as the manifest declares it.
    pub host: String,
    /// The services that may reach it. A host that is declared and granted to
    /// no service cannot be reached.
    pub services: Vec<String>,
}

/// The egress ceiling of `manifest`: every declared host, in its order.
#[must_use]
pub fn ceiling(manifest: &Manifest) -> Vec<CeilingHost> {
    let grants = manifest.grants();
    let declared = manifest.resources.egress.iter();
    declared
        .map(|host| CeilingHost {
            host: host.as_str().to_owned(),
            services: grants
                .iter()
                .filter(|(_, capabilities)| {
                    capabilities.iter().any(|capability| {
                        capability.resource == *host && is_egress(capability.kind)
                    })
                })
                .map(|(service, _)| service.clone())
                .collect(),
        })
        .collect()
}

const fn is_egress(kind: CapabilityKind) -> bool {
    matches!(
        kind,
        CapabilityKind::HttpEgress | CapabilityKind::NetConnect
    )
}

/// Whether some service of `manifest` may reach `host`.
#[must_use]
pub fn admits(manifest: &Manifest, host: &str) -> bool {
    manifest
        .grants()
        .values()
        .flatten()
        .any(|capability| is_egress(capability.kind) && capability.covers(capability.kind, host))
}

/// Whether the grants that count for `feature` admit `host`.
///
/// The name of a bucket is unknown here. A grant then counts when it is a name
/// under the rest of the host, or a pattern that covers such names, which is how
/// the chassis's own preflight reads it (076 B-4).
fn admits_for(manifest: &Manifest, feature: &Feature, host: &str) -> bool {
    let Some(service) = &feature.service else {
        return admits(manifest, host);
    };
    let grants = manifest.grants();
    let mut granted = grants
        .get(service)
        .into_iter()
        .flatten()
        .filter(|capability| capability.kind == CapabilityKind::HttpEgress);
    match host.strip_prefix(ANY_BUCKET) {
        Some(under) => {
            let some_bucket = format!("bucket{under}");
            granted.any(|capability| {
                capability.resource.as_str().ends_with(under)
                    || capability.covers(CapabilityKind::HttpEgress, &some_bucket)
            })
        }
        None => granted.any(|capability| capability.covers(CapabilityKind::HttpEgress, host)),
    }
}

/// One host a feature needs.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct FeatureHost {
    /// The host.
    pub host: String,
    /// Whether the ceiling admits it.
    pub in_ceiling: bool,
}

/// One enabled feature.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct FeatureView {
    /// Its name.
    pub name: String,
    /// The hosts it needs.
    pub hosts: Vec<FeatureHost>,
}

/// The features, each host held to the ceiling of `manifest`.
#[must_use]
pub fn features(manifest: &Manifest, features: &[Feature]) -> Vec<FeatureView> {
    let view = |feature: &Feature, host: &String| FeatureHost {
        host: host.clone(),
        in_ceiling: admits_for(manifest, feature, host),
    };
    features
        .iter()
        .map(|feature| FeatureView {
            name: feature.name.clone(),
            hosts: feature
                .hosts
                .iter()
                .map(|host| view(feature, host))
                .collect(),
        })
        .collect()
}

/// Whether one of the caller's scopes keeps its queries.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct CaptureView {
    /// The scope's id.
    pub scope_id: String,
    /// Its kind; absent while nothing was written to it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Its key; absent for a personal scope too.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Whether its queries are kept.
    pub enabled: bool,
    /// How many are held.
    pub held: u64,
}

impl From<CaptureState> for CaptureView {
    fn from(state: CaptureState) -> Self {
        let (kind, key) = state.named.unzip();
        Self {
            scope_id: state.scope_id,
            kind,
            key: key.filter(|key| !key.is_empty()),
            enabled: state.enabled,
            held: state.held,
        }
    }
}

/// What `GET /status` answers.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct StatusView {
    /// The hosts this instance may reach. Empty by default (041 B-1).
    pub egress: Vec<CeilingHost>,
    /// The enabled features that reach a host.
    pub features: Vec<FeatureView>,
    /// The calls this node made to each host since it started.
    pub outbound_calls: BTreeMap<String, u64>,
    /// The caller's scopes.
    pub query_capture: Vec<CaptureView>,
    /// Whether that is all of them.
    pub query_capture_complete: bool,
}

/// `GET /status`.
pub async fn show(State(api): State<Api>, caller: Caller) -> ApiResult<Json<StatusView>> {
    let manifest = api.app.kernel().manifest();
    let mut scopes = QueryCaptureRepo::states_of_owner(
        api.app.store(),
        caller.sub(),
        now(),
        MAX_SCOPES.saturating_add(1),
    )
    .await?;
    let most = usize::try_from(MAX_SCOPES).unwrap_or(usize::MAX);
    let complete = scopes.len() <= most;
    scopes.truncate(most);
    Ok(Json(StatusView {
        egress: ceiling(manifest),
        features: features(manifest, &api.reach.features),
        outbound_calls: api
            .reach
            .calls
            .as_ref()
            .map(|calls| calls())
            .unwrap_or_default(),
        query_capture: scopes.into_iter().map(CaptureView::from).collect(),
        query_capture_complete: complete,
    }))
}
