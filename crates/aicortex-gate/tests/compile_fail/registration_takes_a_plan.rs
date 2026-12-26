//! Spec 053 FR-005: no staging path takes a registrant and a document. The
//! repository stages a validated plan and nothing else.

use aicortex_store::PredicateRegistryRepo;
use aicortex_types::PredicateSet;
use rahi_store::TxnBuilder;
use rahi_types::{Sub, UnixSeconds};

fn stage(txn: &mut TxnBuilder, set: PredicateSet) {
    let _ = PredicateRegistryRepo::stage_registration(
        txn,
        (Sub::new("sub-tenant"), set),
        UnixSeconds::new(1),
    );
}

fn main() {}
