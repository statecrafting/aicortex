//! Spec 051 FR-012: an `AdmittedRetraction` cannot be made outside the gate.

use aicortex_gate::{AdmittedRetraction, RetractionRequest};

fn forge(request: RetractionRequest) -> AdmittedRetraction {
    AdmittedRetraction { request }
}

fn main() {}
