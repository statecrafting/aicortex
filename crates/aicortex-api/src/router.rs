//! The router the cell returns from `routes`, and what its handlers share
//! (B-1, B-3, B-9).
//!
//! Nothing here constructs a server, a listener, or a middleware chain: the
//! chassis's edge wraps this router in its observation, security headers,
//! CSRF check, rate limiter, and stream gate, and its bearer layer resolves
//! the credential before any handler runs. This file adds only the scope gate
//! per route, through the chassis's own `RequireScope`.

use std::sync::Arc;

use aicortex_gate::Gate;
use aicortex_store::CursorKey;
use axum::Router;
use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::routing::{MethodRouter, delete, get, patch, post, put};
use rahi_edge::{AppState, StreamRoutes};
use rahi_idp::{Bearer, BearerRoutes};
use rahi_types::{Error, Principal, Sub};
use ring::rand::{SecureRandom, SystemRandom};
use tokio::sync::OnceCell;

use crate::error::ApiError;
use crate::events::Events;
use crate::scopes::{ApiScope, scoped};
use crate::search::Search;
use crate::status::Reach;
use crate::{
    agents, capture, claims, clients, coordination, coordination_admin, coordination_changes,
    coordination_findings, coordination_handback, coordination_ingest, coordination_packet,
    coordination_read, coordination_settle, entities, events, memories, query_capture, search,
    status,
};

/// Where the router is mounted (B-1, B-10).
pub const API_PREFIX: &str = "/api/v1";

/// The promotion subtree, which a client credentials token never reaches
/// (B-3, FR-003, `rahi://025` B-4).
pub const PROMOTE_PREFIX: &str = "/api/v1/promote";

/// The review subtree, a person's token only (023 B-8).
pub const REVIEW_PREFIX: &str = "/api/v1/review";

/// The demotion subtree, a person's token only (023 B-6, B-8).
pub const DEMOTE_PREFIX: &str = "/api/v1/demote";

/// The curation subtree, a person's token only (034 B-8).
pub const CURATION_PREFIX: &str = "/api/v1/curation";

/// Whether a scope's queries are kept, a person's token only (040 B-11).
pub const QUERY_CAPTURE_PREFIX: &str = "/api/v1/query-capture";

/// The default ceiling on candidates per capture (B-9).
pub const DEFAULT_MAX_BATCH: usize = 100;

/// How long an `Idempotency-Key` is remembered, in seconds (B-8, D-7).
pub const DEFAULT_IDEMPOTENCY_TTL_SECS: u32 = 24 * 60 * 60;

/// The cache key the listing cursor's signing secret lives under (D-11).
pub const CURSOR_KEY_CACHE_KEY: &str = "aicortex.api.cursor-key";

/// Where this surface accepts a bearer credential (B-3, D-5).
///
/// The whole surface is service-callable, so an importer or the orchestrator
/// holding a client credentials token reaches capture and the listing; the
/// promotion, demotion, and review subtrees are declared for a person's token
/// only (023 B-8), so the chassis refuses a client credentials token there
/// before the handler runs. The longest matching prefix wins.
#[must_use]
pub fn bearer_routes() -> BearerRoutes {
    BearerRoutes::new()
        .service_route(API_PREFIX)
        .route(PROMOTE_PREFIX)
        .route(REVIEW_PREFIX)
        .route(DEMOTE_PREFIX)
        .route(CURATION_PREFIX)
        .route(QUERY_CAPTURE_PREFIX)
}

/// The tunable limits of this surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Candidates per capture (B-9).
    pub max_batch: usize,
    /// How long an idempotency key is remembered, in seconds (B-8).
    pub idempotency_ttl_secs: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_batch: DEFAULT_MAX_BATCH,
            idempotency_ttl_secs: DEFAULT_IDEMPOTENCY_TTL_SECS,
        }
    }
}

/// What every handler shares.
#[derive(Clone)]
pub struct Api {
    /// The chassis's state: store, ledger, kernel, configuration.
    pub app: AppState,
    /// The write gate (013).
    pub gate: Arc<Gate>,
    /// The node's event bus (B-6).
    pub events: Events,
    /// The surface's limits.
    pub limits: Limits,
    /// What `POST /search` is configured with (018, 025).
    pub search: Search,
    /// What `GET /status` says of the app that composed this (041 B-7).
    pub reach: Reach,
    supplied: Arc<Vec<ApiRoute>>,
    cursor: Arc<OnceCell<CursorKey>>,
    signed_webhooks: Option<(MethodRouter<Api>, MethodRouter<Api>)>,
}

/// A route the composing app supplies, whose handler lives above this crate
/// in spec 002's layering (020 D-20, 023 D-2).
///
/// [`router_with`] mounts it inside [`API_PREFIX`] under the scope gate it
/// names, as it does every route of its own, so the handler runs with the same
/// authentication and the same [`Caller`]. A path can be supplied once per
/// method, with a scope for each, as `/memories/{id}` is.
#[derive(Clone)]
pub struct ApiRoute {
    path: &'static str,
    scope: ApiScope,
    also: Option<ApiScope>,
    method: MethodRouter<Api>,
}

impl ApiRoute {
    /// The route at `path` (relative to [`API_PREFIX`]), answering `method`
    /// for a caller holding `scope`.
    #[must_use]
    pub const fn new(path: &'static str, scope: ApiScope, method: MethodRouter<Api>) -> Self {
        Self {
            path,
            scope,
            also: None,
            method,
        }
    }

    /// The same route for a caller that holds `scope` as well (042 D-43).
    #[must_use]
    pub const fn and(mut self, scope: ApiScope) -> Self {
        self.also = Some(scope);
        self
    }
}

impl std::fmt::Debug for Api {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Api")
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}

impl Api {
    /// The surface over the chassis's state, with the shipped gate and limits.
    #[must_use]
    pub fn new(app: AppState) -> Self {
        Self {
            app,
            gate: Arc::new(Gate::standard()),
            events: Events::new(),
            limits: Limits::default(),
            search: Search::default(),
            reach: Reach::default(),
            supplied: Arc::new(Vec::new()),
            cursor: Arc::new(OnceCell::new()),
            signed_webhooks: None,
        }
    }

    /// The same, publishing to `events` instead of a bus of its own, so a
    /// producer outside this crate (the embedding worker, B-6) and this
    /// surface's `GET /events` share one bus on the node.
    #[must_use]
    pub fn with_events(mut self, events: Events) -> Self {
        self.events = events;
        self
    }

    /// The same, with other limits.
    #[must_use]
    pub const fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    /// The same, with other `POST /search` settings: the query embedder, the
    /// clock, trace persistence, and the delivery ceiling.
    #[must_use]
    pub fn with_search(mut self, search: Search) -> Self {
        self.search = search;
        self
    }

    /// The same, with the optional features of the app and what counts its
    /// outbound calls, for `GET /status`.
    #[must_use]
    pub fn with_reach(mut self, reach: Reach) -> Self {
        self.reach = reach;
        self
    }

    /// The same, also serving `routes`, which [`router_with`] mounts beside
    /// its own (020 D-20). The subtrees that take a person's token only are
    /// the chassis declaration of [`bearer_routes`], whoever supplies the
    /// handler.
    #[must_use]
    pub fn with_routes(mut self, routes: impl IntoIterator<Item = ApiRoute>) -> Self {
        let mut all = self.supplied.as_ref().clone();
        all.extend(routes);
        self.supplied = Arc::new(all);
        self
    }

    /// Mount only the two signature-authenticated endpoints outside the scope gate (032 B-1).
    #[must_use]
    pub fn with_signed_webhooks(
        mut self,
        slack: MethodRouter<Api>,
        browser: MethodRouter<Api>,
    ) -> Self {
        self.signed_webhooks = Some((slack, browser));
        self
    }

    /// The key the listing cursor is signed with (D-11).
    ///
    /// Kept in the chassis's replicated cache so every node signs and checks
    /// with the same secret. The first node to need one writes a random key
    /// and every node then reads back whichever write won, so a race costs at
    /// most the cursors signed in that instant. The cache is derived state:
    /// if it is cleared, outstanding cursors stop verifying and a client
    /// starts its listing again, and no decision depends on that.
    ///
    /// # Errors
    ///
    /// The store's error, or [`Error::Integrity`] when no entropy is
    /// available.
    pub async fn cursor_key(&self) -> Result<&CursorKey, Error> {
        self.cursor
            .get_or_try_init(|| async {
                let store = self.app.store();
                if let Some(hex) = store.kv_get::<String>(CURSOR_KEY_CACHE_KEY).await? {
                    return Ok(CursorKey::from_secret(hex.as_bytes()));
                }
                let mut secret = [0_u8; CursorKey::BYTES];
                SystemRandom::new()
                    .fill(&mut secret)
                    .map_err(|_| Error::Integrity("no entropy for the cursor key".to_owned()))?;
                let hex = crate::capture::hex(&secret);
                store.kv_put(CURSOR_KEY_CACHE_KEY, &hex, None).await?;
                let winner = store
                    .kv_get::<String>(CURSOR_KEY_CACHE_KEY)
                    .await?
                    .unwrap_or(hex);
                Ok(CursorKey::from_secret(winner.as_bytes()))
            })
            .await
    }
}

/// Who is asking: the principal the chassis resolved, and the credential.
///
/// Every route is behind a scope gate, which refuses a request with no
/// principal, so a handler that extracts this has one. A request that
/// arrives here without one is answered 401 rather than trusted.
#[derive(Clone, Debug)]
pub struct Caller {
    principal: Principal,
    bearer: Option<Bearer>,
}

impl Caller {
    /// The subject: the only identity (constitution VII).
    #[must_use]
    pub const fn sub(&self) -> &Sub {
        &self.principal.sub
    }

    /// The client that presented the token, when a token was presented.
    #[must_use]
    pub fn client_id(&self) -> Option<&str> {
        self.bearer.as_ref().map(|bearer| bearer.client_id.as_str())
    }

    /// Whether the token carries `scope`, beside the one that its route asks for.
    #[must_use]
    pub fn holds(&self, scope: ApiScope) -> bool {
        self.bearer
            .as_ref()
            .is_some_and(|bearer| scope.satisfied_by(&bearer.scopes))
    }

    /// Whether the subject is a client acting as itself (`rahi://025` B-4).
    #[must_use]
    pub fn is_service(&self) -> bool {
        self.bearer.as_ref().is_some_and(|bearer| bearer.service)
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Caller {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let principal = parts
            .extensions
            .get::<Principal>()
            .cloned()
            .ok_or_else(|| {
                ApiError::from(Error::Unauthorized(
                    "this request carries no credential".to_owned(),
                ))
            })?;
        Ok(Self {
            principal,
            bearer: parts.extensions.get::<Bearer>().cloned(),
        })
    }
}

/// The product router, mounted under [`API_PREFIX`] (B-1, B-4).
///
/// Staged per D-3: `POST /search` arrived with 018 and the entity routes with
/// 017, each mounted here through an `extends` edge on this file.
pub fn router(state: AppState) -> Router {
    router_with(Api::new(state))
}

/// [`router`] over an explicitly built [`Api`].
pub fn router_with(api: Api) -> Router {
    let kernel = api.app.kernel().clone();
    let k = &kernel;
    let mut routes = Router::new()
        .route(
            "/capture",
            scoped(ApiScope::MemoryWrite, k, post(capture::capture)),
        )
        .route(
            "/search",
            scoped(ApiScope::MemoryRead, k, post(search::search)),
        )
        .route(
            "/memories",
            scoped(ApiScope::MemoryRead, k, get(memories::list)),
        )
        .route(
            "/memories/{id}",
            scoped(ApiScope::MemoryRead, k, get(memories::get_one))
                .merge(scoped(ApiScope::MemoryWrite, k, patch(memories::patch_one)))
                .merge(scoped(ApiScope::MemoryDelete, k, delete(memories::erase))),
        )
        .route(
            "/memories/{id}/history",
            scoped(ApiScope::MemoryRead, k, get(memories::history)),
        )
        .route(
            "/entities",
            scoped(ApiScope::MemoryRead, k, get(entities::list)),
        )
        .route(
            "/entities/{id}",
            scoped(ApiScope::MemoryRead, k, get(entities::page)),
        )
        .route(
            "/entities/{id}/neighbors",
            scoped(ApiScope::MemoryRead, k, get(entities::neighbors)),
        )
        .route(
            "/stats",
            scoped(ApiScope::MemoryRead, k, get(memories::stats)),
        )
        .route(
            "/status",
            scoped(ApiScope::MemoryRead, k, get(status::show)),
        )
        .route(
            "/clients/{name}",
            scoped(ApiScope::MemoryRead, k, get(clients::get_snippet)),
        )
        .route(
            "/claims",
            scoped(ApiScope::CoordinationRead, k, get(claims::list)).merge(scoped(
                ApiScope::CoordinationWrite,
                k,
                post(claims::take)
                    .patch(claims::renew)
                    .delete(claims::release),
            )),
        )
        .route(
            "/coordination/requests",
            scoped(ApiScope::CoordinationWrite, k, post(coordination::create)),
        )
        .route(
            "/coordination/requests/{id}",
            scoped(ApiScope::CoordinationRead, k, get(coordination_read::fetch)),
        )
        .route(
            "/coordination/requests/{id}/handbacks",
            scoped(
                ApiScope::CoordinationRead,
                k,
                get(coordination_handback::handbacks),
            ),
        )
        .route(
            "/coordination/changes",
            scoped(
                ApiScope::CoordinationRead,
                k,
                get(coordination_changes::changes),
            ),
        )
        .route(
            "/coordination/packets",
            scoped(
                ApiScope::CoordinationRead,
                k,
                get(coordination_packet::packets),
            ),
        )
        .route(
            "/coordination/cursor",
            scoped(
                ApiScope::CoordinationRead,
                k,
                post(coordination_changes::confirm).delete(coordination_changes::forget),
            ),
        )
        .route(
            "/coordination/inbox",
            scoped(ApiScope::CoordinationRead, k, get(coordination_read::inbox)),
        )
        .route(
            "/coordination/findings",
            scoped(
                ApiScope::CoordinationRead,
                k,
                get(coordination_findings::findings),
            ),
        )
        .route(
            "/coordination/findings/history",
            scoped(
                ApiScope::CoordinationRead,
                k,
                get(coordination_findings::history),
            ),
        )
        .route(
            "/coordination/findings/settle",
            scoped(
                ApiScope::CoordinationWrite,
                k,
                post(coordination_settle::settle),
            ),
        )
        .route(
            "/coordination/outbox",
            scoped(
                ApiScope::CoordinationRead,
                k,
                get(coordination_read::outbox),
            ),
        )
        .route(
            "/coordination/grants",
            scoped(
                ApiScope::CoordinationAdmin,
                k,
                get(coordination_admin::grants)
                    .put(coordination_admin::grant)
                    .delete(coordination_admin::revoke),
            ),
        )
        .route(
            "/coordination/requests/{id}/erase",
            scoped(
                ApiScope::CoordinationAdmin,
                k,
                post(coordination_admin::erase),
            ),
        )
        .route(
            "/coordination/reports/remove",
            scoped(
                ApiScope::CoordinationAdmin,
                k,
                post(coordination_admin::remove_reports),
            ),
        )
        .route(
            "/coordination/ingest",
            scoped(
                ApiScope::CoordinationWrite,
                k,
                post(coordination_ingest::ingest),
            ),
        )
        .route(
            "/coordination/requests/{id}/transitions",
            scoped(ApiScope::CoordinationWrite, k, post(coordination::step)),
        )
        .route(
            "/working",
            scoped(ApiScope::MemoryRead, k, get(agents::list)).merge(scoped(
                ApiScope::MemoryWrite,
                k,
                post(agents::post),
            )),
        )
        .route(
            "/working/{id}",
            scoped(ApiScope::MemoryDelete, k, delete(agents::remove)),
        )
        .route(
            "/agents",
            scoped(ApiScope::CoordinationRead, k, get(agents::agents)),
        )
        .route(
            "/query-capture",
            scoped(ApiScope::MemoryRead, k, get(query_capture::show))
                .merge(scoped(
                    ApiScope::MemoryAdmin,
                    k,
                    put(query_capture::configure),
                ))
                .merge(scoped(
                    ApiScope::MemoryDelete,
                    k,
                    delete(query_capture::clear),
                )),
        )
        .stream_route(
            "/events",
            scoped(ApiScope::MemoryRead, k, get(events::events)),
        );
    for supplied in api.supplied.iter() {
        let mut method = scoped(supplied.scope, k, supplied.method.clone());
        if let Some(also) = supplied.also {
            method = scoped(also, k, method);
        }
        routes = routes.route(supplied.path, method);
    }
    if let Some((slack, browser)) = &api.signed_webhooks {
        routes = routes
            .route("/webhooks/slack", slack.clone())
            .route("/webhooks/browser", browser.clone());
    }
    let routes = routes.with_state(api);
    Router::new().nest(API_PREFIX, routes)
}

/// `routes` without the API prefix and without their scope gates, for the
/// chassis's operator surface (043 B-3).
///
/// The chassis lets a request through to that surface only from the browser
/// session of a person with the operator role. Such a session holds a role and
/// no scope, so the gates of [`router_with`] would refuse it. The [`Caller`] is
/// the same, and so are the memory scopes a handler resolves: the caller's own.
pub fn operator_router(api: Api, routes: impl IntoIterator<Item = ApiRoute>) -> Router {
    routes
        .into_iter()
        .fold(Router::new(), |router, supplied| {
            router.route(supplied.path, supplied.method)
        })
        .with_state(api)
}

/// The two signature-authenticated webhook endpoints alone, under the API
/// prefix and outside every scope gate (032 B-1). [`router_with`] mounts
/// the same two through [`Api::with_signed_webhooks`]; a test that serves
/// them beside a cell builds them here, where routers are built.
pub fn signed_webhooks_router(
    api: Api,
    slack: MethodRouter<Api>,
    browser: MethodRouter<Api>,
) -> Router {
    let routes = Router::new()
        .route("/webhooks/slack", slack)
        .route("/webhooks/browser", browser)
        .with_state(api);
    Router::new().nest(API_PREFIX, routes)
}
