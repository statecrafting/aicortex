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

/// The lines of `source` that are not comments and that `found` picks.
fn lines(source: &str, found: impl Fn(&str) -> bool) -> Vec<&str> {
    source
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with("//") && found(line))
        .collect()
}

/// Whether `line` could make a stored promotion: in Rust, in the JSON of a
/// record, or in SQL over the record or the `trust` column.
fn promotes(line: &str) -> bool {
    const RUST: [&str; 5] = [
        "Promotion::new",
        "PromotionGrant",
        "TrustClass::instruction",
        "TrustClass>",
        "Promotion>",
    ];
    // The name of the class however it is quoted, and the parts of a record.
    // No worker has another use for them; `TrustClass::Instruction`, by which
    // one passes over an instruction, is not among them.
    const STORED: [&str; 8] = [
        "instruction",
        "\"class\"",
        "'class'",
        "\"promotion\"",
        "'promotion'",
        "$.trust",
        "\"trust\"",
        "'trust'",
    ];
    RUST.iter().chain(&STORED).any(|word| line.contains(word)) || writes_trust(line)
}

/// Whether `line` sets a `trust`, which only the assertion class may be given,
/// or inserts a memory by hand.
fn writes_trust(line: &str) -> bool {
    let line = line.to_lowercase();
    let sets = line.match_indices("trust").any(|(at, word)| {
        line.get(at + word.len()..)
            .unwrap_or_default()
            .trim_start_matches(['"', '`', ']', ' '])
            .strip_prefix('=')
            .is_some_and(|value| {
                !value.starts_with('=')
                    && value.trim().trim_end_matches([';', ',']) != "trustclass::assertion"
            })
    });
    let inserts = ["into memory ", "into memory("]
        .iter()
        .any(|words| line.contains(words) || line.ends_with(words.trim_end()));
    sets || inserts
}

/// B-9: a stored promotion is read back from JSON, and the types cannot stop a
/// worker from writing such JSON or such a row itself. So no worker's source
/// has a line that [`promotes`].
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
        let source = std::fs::read_to_string(&path).unwrap();
        let named = lines(&source, promotes);
        assert!(named.is_empty(), "{}: {named:?}", path.display());
    }
}

/// The guard above catches each way a worker would take, and lets pass what
/// the workers do.
#[test]
fn b9_the_guard_sees_sql_json_and_rust() {
    for caught in [
        "let class = TrustClass::instruction(Promotion::new(grant, by, decision));",
        "let class: TrustClass = serde_json::from_str::<TrustClass>(text)?;",
        r#"let stored = json!({"class": class, "promotion": promotion});"#,
        r#"record["trust"] = stored;"#,
        "draft.trust = TrustClass::Assertion.or(stored);",
        "UPDATE memory SET trust = 'instruction' WHERE id = ?1",
        "UPDATE memory SET status = 'active', trust=?2 WHERE id = ?1",
        r#"UPDATE memory SET "trust" = ?2 WHERE id = ?1"#,
        "update memory set TRUST = ?2 where id = ?1",
        "SET record = json_set(record, '$.trust.class', 'instruction')",
        "SET record = json_set(record, '$.trust', json(?2))",
        "SET record = json_patch(record, json_object('trust', json(?2)))",
        "INSERT INTO memory (id, scope_id, record) VALUES (?1, ?2, ?3)",
        "INSERT OR REPLACE INTO memory",
    ] {
        assert_eq!(lines(caught, promotes), [caught]);
    }
    for passes in [
        "// UPDATE memory SET trust = 'instruction'",
        "if matches!(memory.trust, TrustClass::Instruction { .. }) {",
        "&& earlier.memory.trust == later.memory.trust",
        "draft.trust = TrustClass::Assertion;",
        "draft.trust = TrustClass::Assertion",
        "UPDATE memory SET valid_until = ?3 WHERE scope_id = ?1 AND id = ?2",
        "INSERT INTO memory_source (memory_id, scope_id) VALUES (?1, ?2)",
    ] {
        assert!(lines(passes, promotes).is_empty(), "{passes}");
    }
}

/// 011 D-7: only the cell's composition takes the grant.
#[test]
fn d7_only_the_cell_takes_the_grant() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut found = Vec::new();
    for folder in ["crates", "apps", "fixtures"] {
        for entry in std::fs::read_dir(root.join(folder)).unwrap() {
            let src = entry.unwrap().path().join("src");
            if src.is_dir() {
                sources(&src, &mut found);
            }
        }
    }
    assert!(found.len() > 50, "only {} files were read", found.len());
    let takes: Vec<&Path> = found
        .iter()
        .flat_map(|path| {
            let source = std::fs::read_to_string(path).unwrap();
            let count = lines(&source, |line| line.contains("PromotionGrant::take")).len();
            std::iter::repeat_n(path.strip_prefix(&root).unwrap(), count)
        })
        .collect();
    assert_eq!(takes, [Path::new("apps/aicortex/src/cell.rs")]);
}
