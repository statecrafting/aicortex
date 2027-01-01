//! The aicortex cell (spec 010 B-3): the manifest, migrations, and routers
//! the chassis mounts, plus product checks that extend chassis operations.
//!
//! Later specs extend this file additively: a crate that owns schema adds
//! its migrations to [`Cell::migrations`], and a surface crate merges its
//! router into [`Cell::routes`]. Each such spec declares an `extends` edge
//! on this file.

#![forbid(unsafe_code)]

pub mod coordination_service;
pub mod credential_key;
pub mod curation_service;
pub mod decision_outbox_service;
pub mod egress_status;
mod embedding;
pub mod embedding_fetch;
pub mod embedding_preflight;
pub mod embedding_service;
mod erasure_operator;
pub mod graph_preflight;
pub mod graph_service;
pub mod ingest_preflight;
pub mod ingest_surface;
pub mod notification_service;
mod operator;
pub mod product_metrics;
pub mod promotion_expiry_service;
pub mod query_capture_service;
pub mod readiness;
pub mod search_surface;
pub mod working_notes_service;

use std::sync::OnceLock;

use aicortex_api::{Api, Events};
use aicortex_curate::PromotionGrant;
use aicortex_store::OpenerGrant;
use axum::Router;
use rahi_cli::{AppCheck, Cell, ManagedService, ServiceShutdown};
use rahi_edge::{AppState, probes::CellReadiness};
use rahi_idp::BearerRoutes;
use rahi_store::{Migration, MigrationSet};
use rahi_types::{EnvReader, Error, Result};

/// The node's event bus (spec 020 B-6, D-15).
///
/// `routes` and `services` are built apart from one `AppState` the chassis
/// owns, so the bus that `GET /events` subscribes to and the one the embedding
/// worker publishes to are joined here, once per process. It carries ids,
/// codes, and states, and no store handle (B-5, D-9).
#[must_use]
pub fn events() -> Events {
    static BUS: OnceLock<Events> = OnceLock::new();
    BUS.get_or_init(Events::new).clone()
}

/// The cell.
///
/// It holds no state. The chassis builds one [`AppState`] (the store, the
/// ledger, the kernel) and hands it to the routers, which clone it into
/// their handlers; no handle lives in a global (B-5 as amended, D-9).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Aicortex;

impl Aicortex {
    /// The capability ceiling, embedded at build (B-4).
    pub const MANIFEST: &'static str = include_str!("../manifest.toml");
}

/// The operator router over an explicit environment.
///
/// [`Cell::operator_routes`] calls it with the process environment; a test
/// supplies a map, because the provider configuration is read here (015 D-27).
pub fn operator_router(state: AppState, env: &dyn EnvReader) -> Router {
    embedding::mount(Router::new())
        .with_state(embedding::Embedding::new(state.clone(), env))
        .merge({
            let router = erasure_operator::mount(coordination_service::mount(Router::new()));
            operator::mount(router).with_state(state.clone())
        })
        .merge(operator::own_runs(state, env))
}

/// Where uploads wait for the run that reads them.
fn staging(state: &AppState) -> std::sync::Arc<aicortex_ingest::upload::Staging> {
    let root = state.config().data_dir.join("uploads");
    std::sync::Arc::new(aicortex_ingest::upload::Staging::new(root))
}

/// The process's grants, kept for a cell composed again in the same process.
/// The cell is the first to ask for them; one that something else took stays
/// absent for the life of the process.
struct Grants {
    /// The right to open source credentials (065 B-5).
    opener: Option<OpenerGrant>,
    /// The right to promote a memory (011 D-7).
    promotion: Option<PromotionGrant>,
}

fn grants() -> &'static Grants {
    static GRANTS: OnceLock<Grants> = OnceLock::new();
    GRANTS.get_or_init(|| Grants {
        opener: OpenerGrant::take(),
        promotion: PromotionGrant::take(),
    })
}

/// Take the grants the composition needs, or refuse to start (065 D-16, 011
/// D-7).
///
/// [`Cell::services`] calls it, and `serve` stops on its error.
///
/// # Errors
///
/// [`Error::Config`] when a grant was taken before the first composition.
pub fn claim_grants() -> Result<()> {
    let taken = |code: &str, right: &str| {
        Err(Error::Config(format!(
            "{code}: something took the right to {right} before the cell was composed, so it \
             does not start"
        )))
    };
    match grants() {
        Grants { opener: None, .. } => taken("opener_grant_taken", "open source credentials"),
        Grants {
            promotion: None, ..
        } => taken("promotion_grant_taken", "promote a memory"),
        Grants { .. } => Ok(()),
    }
}

impl Cell for Aicortex {
    fn manifest() -> &'static str {
        Self::MANIFEST
    }

    /// Every crate that owns schema contributes here, in version order.
    ///
    /// `aicortex-store` owns the memory schema (spec 012 B-1): the chassis's
    /// coordination tables at version 1, because a capture stages outbox work
    /// in its own transaction, and the five memory tables at version 2. A
    /// later spec that owns a table appends to that crate's list rather than
    /// to this one, so this seam stays a single call.
    fn migrations() -> &'static [Migration] {
        aicortex_store::migrations()
    }

    fn migration_sets() -> Vec<MigrationSet> {
        vec![rahi_store::coordination_set(), rahi_store::receipt_set()]
    }

    /// The merged product router: spec 020's HTTP API under `/api/v1`, with
    /// spec 023's review routes and spec 030's source run routes supplied
    /// through its extension seam (020 D-20, 023 D-2, 030 D-2), and spec
    /// 021's MCP server at `/mcp`, over one event bus.
    ///
    /// This cannot fail. When the grant was gone, the boot ends with its error
    /// in [`Cell::services`], before anything listens, so what is composed here
    /// without it never answers a request.
    fn routes(state: AppState) -> Router {
        let staging = staging(&state);
        let runner = ingest_surface::runner(
            &rahi_cli::process_env(),
            &staging,
            state.kernel().manifest(),
            grants().opener.as_ref(),
        );
        let sources = runner.registry().iter();
        let sources = sources.map(|source| source.id().to_string()).collect();
        let env = rahi_cli::process_env();
        let reach = egress_status::reach(&env, runner.registry());
        let credential_key = credential_key::reader(env.clone());
        let webhooks = aicortex_ingest::webhook::Webhooks::new(rahi_kernel::Secrets::new(
            std::sync::Arc::new(move |name: &str| {
                (name == aicortex_ingest::webhook::SLACK_SECRET)
                    .then(|| env.get("AICORTEX_SLACK_SIGNING_SECRET").cloned())
                    .flatten()
            }),
        ));
        let (slack, browser) = webhooks.signed_routes();
        let api = Api::new(state)
            .with_events(events())
            .with_search(search_surface::search(&rahi_cli::process_env()))
            .with_reach(reach)
            .with_routes(aicortex_curate::routes::routes(grants().promotion.as_ref()))
            .with_routes(aicortex_ingest::routes::routes(runner))
            .with_routes(aicortex_ingest::portable::import_route::routes(
                std::sync::Arc::clone(&staging),
                graph_service::EXTRACTOR_VERSION,
            ))
            .with_routes(aicortex_ingest::upload::routes(staging))
            .with_routes(aicortex_api::credentials::routes(credential_key, sources))
            .with_routes(aicortex_ingest::portable::route::routes())
            .with_routes(aicortex_ingest::sources::decision_feed::routes())
            .with_routes(webhooks.routes())
            .with_signed_webhooks(slack, browser);
        aicortex_api::router_with(api.clone()).merge(aicortex_mcp::router(api))
    }

    /// Where a bearer credential is accepted (spec 020 B-3, D-5): the whole
    /// API, service-callable except the promotion subtree, and the MCP
    /// endpoint (spec 021 B-4).
    fn bearer_routes() -> BearerRoutes {
        aicortex_mcp::bearer_routes(aicortex_api::bearer_routes())
    }

    /// The operator surface, mounted by the chassis behind the operator
    /// role. Spec 015 adds the embedding verbs (activate, re-embed, drop,
    /// status); the provider configuration is read from the process
    /// environment once, here. Spec 014 adds its B-12 route.
    fn operator_routes(state: AppState) -> Router {
        operator_router(state, &rahi_cli::process_env())
    }

    /// The embedding preflight check (spec 015 B-3, AC-2, FR-005): the
    /// configured provider against the manifest ceiling, then the active
    /// revision, queue health, and coverage from the read-only store view;
    /// and the graph check (spec 017 AC-2): entity and edge counts per scope
    /// and the extraction dead-letter count; and the ingest check (spec 030
    /// AC-2): the registered sources, their hosts, and the last run of each
    /// per scope; and the egress check (spec 041 B-7): the ceiling, the enabled
    /// features that need a host, and which scopes keep their queries; and how many
    /// notices wait to be published (spec 012 D-13).
    fn preflight_checks() -> Vec<AppCheck> {
        vec![
            embedding_preflight::check(),
            graph_preflight::check(),
            decision_outbox_service::check(),
            notification_service::check(),
            ingest_preflight::check(),
            credential_key::check(),
            egress_status::check(),
        ]
    }

    /// What `/readyz` reports as degraded (spec 043 B-6): an active embedding
    /// model this process cannot serve, and work that used up its attempts.
    fn readiness_checks(state: AppState) -> Vec<CellReadiness> {
        readiness::checks(&state, &rahi_cli::process_env())
    }

    /// The embedding worker and its metrics collector as managed services
    /// (spec 015 B-2, D-25), the curation schedule (spec 034 B-1), then the
    /// extraction worker (spec 017 B-7), the
    /// Decision outbox (spec 024 B-7) and promotion expiry (spec 023 B-7). A
    /// malformed or un-admitted provider configuration fails the composition,
    /// so `serve` refuses to start rather than failing at first use, and so
    /// does an intake policy that names neither choice (spec 030 D-7), and a
    /// scrub pattern that cannot be read (spec 040 D-29).
    ///
    /// The counts on `/metrics` come from one more service (spec 043 B-5), and one
    /// publishes what the writes staged in the outbox (spec 012 D-13).
    fn services(state: AppState, shutdown: ServiceShutdown) -> Result<Vec<ManagedService>> {
        claim_grants()?;
        ingest_surface::policy(&rahi_cli::process_env())?;
        search_surface::scrub_patterns(&rahi_cli::process_env())?;
        let mut services = embedding_service::compose(&state, &shutdown, &rahi_cli::process_env())?;
        services.extend(curation_service::compose(&state, &shutdown, events())?);
        services.extend(graph_service::compose(&state, &shutdown)?);
        services.extend(decision_outbox_service::compose(&state, &shutdown)?);
        services.extend(notification_service::compose(&state, &shutdown)?);
        services.extend(coordination_service::compose(&state, &shutdown, events())?);
        services.extend(promotion_expiry_service::compose(&state, &shutdown)?);
        services.extend(credential_key::compose(
            &state,
            &shutdown,
            rahi_cli::process_env(),
        )?);
        services.extend(working_notes_service::compose(&state, &shutdown)?);
        services.extend(query_capture_service::compose(&state, &shutdown)?);
        services.extend(product_metrics::compose(&state, &shutdown)?);
        services.extend(readiness::compose(&state, &shutdown)?);
        Ok(services)
    }
}
