//! The product's own HTTP surface (spec 020), mounted by the cell into
//! rahi's edge.
//!
//! The predecessor authorized everything with one static key in a query
//! string (`openbrain://static-shared-key`). Here every route is reached with
//! a rauthy-issued credential that the chassis validates, resolved to rahi's
//! `Principal`, and gated by an OAuth scope that names what it permits
//! ([`scopes`]). This crate mints no credential, holds no key, and runs no
//! server: the cell returns [`router`] from `Cell::routes` and declares
//! [`bearer_routes`] from `Cell::bearer_routes`, and the chassis does the
//! rest.
//!
//! - [`router`]: the routes under `/api/v1`, each behind its scope gate, and
//!   the seam through which the composing app supplies more ([`ApiRoute`]).
//! - [`capture`]: `POST /capture`, through the write gate, idempotent.
//! - [`memories`]: listing, detail, correction, supersession, erasure,
//!   and counts.
//! - [`clients`]: `GET /clients/{name}`, the filled-in snippet for a client (022).
//! - [`agents`]: `/working` and `/agents`, the notes between agents (035).
//! - [`claims`]: `/claims`, the work claims agents coordinate over (035).
//! - [`coordination`], [`coordination_read`] and [`coordination_changes`]: requests
//!   between sessions, the steps they take, the views of them, and catching up (045).
//! - [`coordination_packet`]: one request for one recipient, to be read elsewhere (045).
//! - [`coordination_handback`]: what came back for a request (045).
//! - [`coordination_admin`]: who takes part in that, and erasing a request (045).
//! - [`events`]: `GET /events`, the chassis-declared progress stream.
//! - [`search`] and [`entities`]: `POST /search` (018, 025) and the entity
//!   routes (017), staged by 020 D-3.
//! - [`pointers`]: the entity pointer block a search may carry (026).
//! - [`credentials`]: the secrets a person stores for their sources (065).
//! - [`dto`]: the wire types; inputs reject unknown fields.
//! - [`error`]: RFC 9457 problem documents with a stable type per reason.
//!
//! Memory bodies leave only inside the envelope of spec 019; no type here
//! carries a body any other way.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod agents;
pub mod capture;
pub mod claims;
pub mod clients;
pub mod coordination;
pub mod coordination_admin;
pub mod coordination_changes;
pub mod coordination_findings;
pub mod coordination_handback;
pub mod coordination_ingest;
pub mod coordination_packet;
pub mod coordination_read;
pub mod coordination_settle;
pub mod credentials;
pub mod dto;
pub mod entities;
pub mod error;
pub mod events;
pub mod memories;
pub mod pointers;
pub mod query_capture;
pub mod router;
pub mod scopes;
pub mod search;
pub mod status;
pub mod verdicts;

pub use aicortex_recall::Channel;
pub use error::{ApiError, ApiResult, Problem};
pub use events::{ApiEvent, Events};
pub use query_capture::{CaptureOutcome, QueryCapture};
pub use router::{
    API_PREFIX, Api, ApiRoute, Caller, DEMOTE_PREFIX, Limits, PROMOTE_PREFIX, QUERY_CAPTURE_PREFIX,
    REVIEW_PREFIX, bearer_routes, operator_router, router, router_with, signed_webhooks_router,
};
pub use scopes::ApiScope;
pub use search::{QueryEmbedder, Search};
pub use status::{Feature, Reach};
