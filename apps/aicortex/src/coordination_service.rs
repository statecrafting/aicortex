//! What runs behind coordination, and what its operator does (spec 045 B-4, D-36).
//!
//! One service wakes the recipients of what nobody fetched yet. Another puts each
//! wakeup that this node publishes on its event bus, for the owner of the scope.
//! A wakeup is a hint: nothing rests on it, because consumers poll.
//!
//! `POST /operator/coordination/requeue` starts over with dead deliveries of one
//! scope. The chassis mounts it behind the operator role, which is its only gate.
//! It changes nothing but the state of deliveries and answers counts: never the id
//! of a request, a name or a text.
#![forbid(unsafe_code)]

use std::{future::Future, num::NonZeroU32, sync::OnceLock, time::Duration};

use aicortex_api::Events;
use aicortex_api::coordination::is_uuid;
use aicortex_api::events::{ApiEvent, EVENT_COORDINATION, EventData};
use aicortex_embed::unix_now;
use aicortex_store::{CoordinationReports, CoordinationWakeups, MAX_REQUEUED, WAKEUP_KIND};
use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use prometheus::{IntCounter, Registry};
use rahi_cli::{ManagedService, ServiceShutdown};
use rahi_edge::{AppState, EdgeResult};
use rahi_store::{Envelope, Listen, Notify, StoreHandle};
use rahi_types::{Error, Result, Sub};
use serde::Deserialize;
use serde_json::{Value, json};

/// The service that wakes again.
pub const WAKEUPS_NAME: &str = "coordination-wakeups";
/// The service that puts wakeups on the bus.
pub const EVENTS_NAME: &str = "coordination-events";

/// Between two passes, when the last one left nothing that is due.
const INTERVAL: Duration = Duration::from_secs(60);

#[derive(Clone)]
struct Metrics {
    dead: IntCounter,
    errors: IntCounter,
    refused: IntCounter,
}

fn metrics(registry: Option<&Registry>) -> Result<Metrics> {
    static METRICS: OnceLock<Metrics> = OnceLock::new();
    let invalid = |_| Error::Config("invalid coordination metric".to_owned());
    let metrics = if let Some(metrics) = METRICS.get() {
        metrics
    } else {
        let dead = IntCounter::new(
            "aicortex_coordination_dead_total",
            "Deliveries whose recipients are not woken any more",
        )
        .map_err(invalid)?;
        let errors = IntCounter::new(
            "aicortex_coordination_wakeup_errors_total",
            "Passes over the deliveries that failed",
        )
        .map_err(invalid)?;
        let refused = IntCounter::new(
            "aicortex_coordination_reports_refused_total",
            "Reports that were not kept because their scope is full",
        )
        .map_err(invalid)?;
        METRICS.get_or_init(|| Metrics {
            dead,
            errors,
            refused,
        })
    };
    if let Some(registry) = registry {
        // Repeated composition reuses these same collectors.
        let _ = registry.register(Box::new(metrics.dead.clone()));
        let _ = registry.register(Box::new(metrics.errors.clone()));
        let _ = registry.register(Box::new(metrics.refused.clone()));
    }
    Ok(metrics.clone())
}

/// Compose both services with the chassis stop signal.
///
/// # Errors
///
/// Invalid metric configuration.
pub fn compose(
    state: &AppState,
    shutdown: &ServiceShutdown,
    bus: Events,
) -> Result<Vec<ManagedService>> {
    let obs = rahi_edge::obs::current();
    metrics(obs.as_ref().map(|obs| obs.metrics().registry()))?;
    let signal = shutdown.clone();
    let stop = move || {
        let signal = signal.clone();
        async move { signal.cancelled().await }
    };
    let store = state.store().clone();
    // It listens from here on, so it hears what the first drain publishes.
    let listener = Notify::new(store.clone()).listen();
    Ok(vec![
        ManagedService::new(WAKEUPS_NAME, wake(store, stop.clone())),
        ManagedService::new(EVENTS_NAME, tell(listener, bus, stop)),
    ])
}

/// Make a pass each minute, and at once while there is more to do, until stopped.
/// Every node runs it (D-29).
///
/// # Errors
///
/// Invalid metric configuration. A failed pass is counted and tried again.
pub async fn wake<S, Fut>(store: StoreHandle, stop: S) -> Result<()>
where
    S: Fn() -> Fut,
    Fut: Future<Output = ()>,
{
    let metrics = metrics(None)?;
    loop {
        metrics.refused.inc_by(CoordinationReports::take_refused());
        let done = tokio::select! {
            biased;
            () = stop() => return Ok(()),
            done = CoordinationWakeups::pass(&store, unix_now()) => done,
        };
        match done {
            Ok(done) => {
                metrics.dead.inc_by(done.dead);
                if done.more {
                    continue;
                }
            }
            Err(_) => metrics.errors.inc(),
        }
        tokio::select! {
            biased;
            () = stop() => return Ok(()),
            () = tokio::time::sleep(INTERVAL) => {}
        }
    }
}

/// Put every wakeup that `listener` hears on `bus`, until stopped.
///
/// # Errors
///
/// None.
pub async fn tell<S, Fut>(mut listener: Listen, bus: Events, stop: S) -> Result<()>
where
    S: Fn() -> Fut,
    Fut: Future<Output = ()>,
{
    loop {
        let heard = tokio::select! {
            biased;
            () = stop() => return Ok(()),
            heard = listener.recv() => heard,
        };
        let Some(notice) = heard else {
            stop().await;
            return Ok(());
        };
        if let Some(event) = event(notice) {
            bus.publish(event);
        }
    }
}

/// The event of a wakeup. A notice of any other kind has none here, because its
/// producer puts its own on the bus.
fn event(notice: Envelope) -> Option<ApiEvent> {
    let owner = notice.tenant.filter(|owner| !owner.is_empty())?;
    (notice.kind == WAKEUP_KIND).then(|| ApiEvent {
        owner: Sub::new(owner),
        name: EVENT_COORDINATION,
        data: EventData {
            scope: notice.name,
            id: None,
            state: "changed".to_owned(),
            reason_code: None,
            counts: None,
        },
    })
}

/// One revision of a request.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Revision {
    id: String,
    revision: NonZeroU32,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RequeueRequest {
    scope_id: String,
    /// The deliveries of one revision. Without it, those of the whole scope, at most
    /// [`MAX_REQUEUED`] in a request.
    request: Option<Revision>,
}

/// Mount the route onto the operator router the cell builds.
pub fn mount(router: Router<AppState>) -> Router<AppState> {
    router.route("/coordination/requeue", post(requeue))
}

async fn requeue(
    State(state): State<AppState>,
    Json(asked): Json<RequeueRequest>,
) -> EdgeResult<Json<Value>> {
    let only = asked
        .request
        .as_ref()
        .map(|one| (one.id.as_str(), one.revision));
    if only.is_some_and(|(id, _)| !is_uuid(id)) {
        let what = "a request id is a UUID in lower case, with hyphens";
        return Err(Error::Validation(what.to_owned()).into());
    }
    let (store, scope) = (state.store(), &asked.scope_id);
    let requeued = CoordinationWakeups::requeue(store, scope, only, unix_now()).await?;
    Ok(Json(json!({
        "scope_id": scope,
        "requeued": requeued,
        "limit": MAX_REQUEUED,
        "dead_deliveries": CoordinationWakeups::dead(store, scope).await?,
    })))
}
