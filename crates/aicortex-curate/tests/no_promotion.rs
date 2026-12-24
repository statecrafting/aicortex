//! No curator makes an instruction (spec 034 B-9, FR-007, D-34).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};

/// The modules that act on a person's decision (023): one promotes, one
/// approves a request to, and one is the routes for both. The crate root only
/// passes the grant's type on to the cell.
const FOR_A_PERSON: [&str; 4] = ["promotion.rs", "review.rs", "routes.rs", "lib.rs"];

/// FR-007: without the grant, no way to one compiles.
#[test]
fn fr007_a_curator_cannot_construct_an_instruction() {
    let cases = trybuild::TestCases::new();
    cases.compile_fail("tests/compile_fail/*.rs");
}

fn sources(folder: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, found);
        } else if path.extension().is_some_and(|kind| kind == "rs") {
            found.push(path);
        }
    }
}

/// The lines of `path` that are not comments and hold one of `words`.
fn naming(path: &Path, words: &[&str]) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .filter(|line| words.iter().any(|word| line.contains(word)))
        .map(|line| format!("{}: {}", path.display(), line.trim()))
        .collect()
}

/// B-9: a stored promotion is read back from JSON, and the types cannot stop a
/// worker from writing such JSON itself. So no worker names the grant, or the
/// parts of a stored trust class.
#[test]
fn b9_no_worker_builds_a_stored_promotion() {
    let mut found = Vec::new();
    sources(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut found,
    );
    found.retain(|path| !FOR_A_PERSON.iter().any(|name| path.ends_with(name)));
    assert!(found.len() >= 6, "only {} modules were read", found.len());
    for path in found {
        let named = naming(
            &path,
            &[
                "Promotion::new",
                "PromotionGrant",
                "TrustClass::instruction",
                "TrustClass>",
                "Promotion>",
                "\"class\"",
                "\"promotion\"",
                "\"instruction\"",
            ],
        );
        assert!(named.is_empty(), "{named:?}");
    }
}

/// 011 D-7: only the cell's composition takes the grant.
#[test]
fn d7_only_the_cell_takes_the_grant() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut found = Vec::new();
    for folder in ["crates", "apps"] {
        for entry in std::fs::read_dir(root.join(folder)).unwrap() {
            let src = entry.unwrap().path().join("src");
            if src.is_dir() {
                sources(&src, &mut found);
            }
        }
    }
    assert!(found.len() > 50, "only {} files were read", found.len());
    let takes: Vec<String> = found
        .iter()
        .flat_map(|path| naming(path, &["PromotionGrant::take"]))
        .collect();
    assert!(
        takes.len() == 1 && takes.iter().all(|line| line.contains("cell.rs")),
        "{takes:?}"
    );
}
