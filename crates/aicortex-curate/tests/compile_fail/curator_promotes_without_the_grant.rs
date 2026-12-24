//! B-9, FR-007: a worker does hold the person who configured it and the
//! Decision of its run. Without the grant they make no promotion.

use aicortex_types::{DecisionRef, Promotion, TrustClass};
use rahi_types::Sub;

fn raise(configured_by: Sub, decision: DecisionRef) -> TrustClass {
    TrustClass::instruction(Promotion::new(configured_by, decision))
}

fn main() {
    let _ = raise;
}
