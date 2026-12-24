//! B-9, FR-007: a curator cannot name the instruction variant, not even with
//! the authority another memory already has.

use aicortex_types::{Memory, TrustClass};

fn raise(output: &mut Memory, source: &Memory) {
    if let Some(promotion) = source.trust.promotion() {
        output.trust = TrustClass::Instruction(promotion.clone());
    }
}

fn main() {
    let _ = raise;
}
