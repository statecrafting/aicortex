//! B-9, FR-007: a run and its worker are no authority. A promotion takes a
//! person and a decision, and neither a worker nor a run is one.

use aicortex_store::curation_runs::CurationRun;
use aicortex_types::{Promotion, PromotionGrant, TrustClass};

fn raise(grant: &PromotionGrant, run: &CurationRun) -> TrustClass {
    TrustClass::instruction(Promotion::new(grant, run.worker, run.id.clone()))
}

fn main() {
    let _ = raise;
}
