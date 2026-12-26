//! Spec 053 FR-005: an authorized predicate registration has no public
//! constructor. A caller that holds an operator's name and a document cannot
//! make one; only validation against the operator's configuration can.

use aicortex_store::{AuthorizedPredicateRegistration, PredicateRegistrationIdentity};
use rahi_types::Sub;

fn forge(identity: PredicateRegistrationIdentity, document: String) {
    let _ = AuthorizedPredicateRegistration {
        identity,
        operator: Sub::new("sub-tenant"),
        document,
        follows: -1,
    };
}

fn main() {}
