//! No curator makes an instruction (spec 034 B-9, FR-007).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;

/// The one module that promotes, on a person's decision (024).
const PROMOTES: &str = "promotion.rs";

/// FR-007: the ways to one that need no person do not compile.
#[test]
fn fr007_a_curator_cannot_construct_an_instruction() {
    let cases = trybuild::TestCases::new();
    cases.compile_fail("tests/compile_fail/*.rs");
}

/// B-9: a worker does hold the subject who configured it and the Decision of
/// its run, which together would make a `Promotion`. The types cannot refuse
/// that, so no other module of the crate may make one.
#[test]
fn b9_no_worker_makes_a_promotion() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut read = 0;
    for entry in std::fs::read_dir(src).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap().to_owned();
        assert!(path.is_file(), "{name} is a folder this test does not read");
        if name == PROMOTES {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        for word in ["Promotion::new", "TrustClass::instruction"] {
            assert!(!text.contains(word), "{name} names {word}");
        }
        read += 1;
    }
    assert!(read >= 8, "only {read} modules were read");
}
