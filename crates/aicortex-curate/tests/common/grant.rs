//! The process's one right to promote, shared by the tests of a file.

use std::sync::OnceLock;

use aicortex_types::PromotionGrant;

pub fn grant() -> &'static PromotionGrant {
    static GRANT: OnceLock<PromotionGrant> = OnceLock::new();
    GRANT.get_or_init(|| PromotionGrant::take().expect("the first to ask"))
}
