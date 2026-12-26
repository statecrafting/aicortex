//! Recall before and after a curation cycle, on a fixture that every kind of
//! replacement happens in (spec 040 AC-5).
//!
//! Nothing here measures retrieval quality: the vectors are written by hand.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::collections::BTreeMap;
use std::fmt::Write as _;

use aicortex_embed::{Billing, EmbeddingProvider, ModelId, Vector};
use aicortex_eval::curation::{Cycle, Work, cycle};
use aicortex_eval::{Corpus, Profile};
use aicortex_recall::Weights;
use rahi_types::Error;

/// 2026-01-01.
const FIRST: u64 = 1_767_225_600;
const DAY: u64 = 86_400;

/// Long enough to be split. The bill is in its last sentence, so not in its
/// first part.
fn diary() -> String {
    let mut text = String::new();
    for n in 1..=20 {
        let _ = write!(
            text,
            "On day {n} the roof of the boat house was repaired by two people. "
        );
    }
    text + "The bill for that work is in the blue folder."
}

/// One direction per subject, so equal subjects are equal vectors.
struct Subjects;

impl EmbeddingProvider for Subjects {
    fn id(&self) -> ModelId {
        ModelId::new("subjects").unwrap()
    }

    fn dims(&self) -> u16 {
        4
    }

    fn normalized(&self) -> bool {
        true
    }

    async fn embed(&self, batch: &[&str]) -> Result<Vec<Vector>, Error> {
        batch
            .iter()
            .map(|text| {
                Vector::new(if text.contains("kite") {
                    vec![1.0, 0.0, 0.0, 0.0]
                } else if text.contains("bill") {
                    vec![0.0, 1.0, 0.0, 0.0]
                } else if text.contains("canoe") {
                    vec![0.0, 0.0, 1.0, 0.0]
                } else {
                    vec![0.0, 0.0, 0.0, 1.0]
                })
            })
            .collect()
    }

    fn billing(&self) -> Billing {
        Billing::InProcess
    }
}

fn id(n: u64) -> String {
    format!("019b0000-0000-7000-8000-{n:012x}")
}

/// Two pairs that say the same, a note that is split, and nine memories that are
/// left alone. Every query is judged to be answered by one memory.
fn corpus(queries: &[(&str, &str, u64)]) -> Corpus {
    let mut memories = String::from("format = 1\n");
    let mut add = |n: u64, text: &str| {
        let _ = write!(
            memories,
            "[[memory]]\nid = \"{}\"\nkind = \"observation\"\ncreated = {}\ntext = \"{text}\"\n",
            id(n),
            FIRST + n * DAY,
        );
    };
    add(1, "The kite needs a new tail.");
    add(2, "The kite needs new tail");
    add(3, &diary());
    for n in 5..=13 {
        add(n, &format!("Pear tree number {n} was watered."));
    }
    add(4, "A canoe needs new paint.");
    add(14, "The canoe needs new paint.");
    let mut asked = String::from("format = 1\n");
    let mut judged = String::from("format = 1\n");
    for (name, text, answer) in queries {
        let _ = write!(
            asked,
            "[[query]]\nid = \"{name}\"\ncategory = \"paraphrase\"\norigin = \"authored\"\n\
             text = \"{text}\"\n"
        );
        let _ = write!(
            judged,
            "[[judgment]]\nquery = \"{name}\"\njudged_by = {{ kind = \"agent\", name = \"fixture\" }}\n\
             judged_on = 2026-12-25\nnote = \"Fixture.\"\n\
             grades = [{{ memory = \"{}\", grade = 3 }}]\n",
            id(*answer),
        );
    }
    Corpus::parse(&memories, &asked, &judged).unwrap()
}

/// One channel alone, and as many results.
fn profile(vector: f64, recency: f64, k: usize) -> Profile {
    let mut profile = Profile::standard();
    profile.recall.weights = Weights {
        vector,
        text: 0.0,
        recency,
        graph: 0.0,
    };
    profile.k = k;
    profile
}

#[tokio::test(flavor = "multi_thread")]
async fn ac5_a_replaced_memory_is_found_through_what_replaced_it() {
    // The judged memories are the one that is merged away and the one that is
    // split, so neither id can be returned after the cycle.
    let corpus = corpus(&[
        ("bill", "Where is the bill?", 3),
        ("kite", "What about the kite?", 2),
    ]);
    let measured = cycle(&corpus, &profile(1.0, 0.0, 2), Subjects)
        .await
        .unwrap();
    let whole = [1.0; 3];
    assert_eq!(measured.queries["kite"], (whole, whole));
    assert_eq!(measured.queries["bill"], (whole, whole));
    assert!(measured.passed());

    let retired = |worker: &str| (measured.work[worker].retired, measured.work[worker].created);
    let (split, parts) = retired("atomize");
    assert_eq!(split, 1);
    assert!(parts > 1);
    assert_eq!(retired("consolidate"), (2, 0));
    assert_eq!(retired("digest"), (0, 1));

    let report = measured.to_toml("fixture", "default");
    let parsed: toml::Table = toml::from_str(&report).unwrap();
    assert_eq!(parsed["passed"].as_bool(), Some(true));
    assert_eq!(parsed["recall"]["after"]["at_5"].as_float(), Some(1.0));
    assert_eq!(
        parsed["work"]["atomize"]["created"].as_integer(),
        Some(i64::from(parts))
    );
    assert!(parsed.get("queries").is_none(), "nothing moved: {report}");
    assert!(!report.contains("kite needs"), "the report holds no text");
}

#[tokio::test(flavor = "multi_thread")]
async fn ac5_a_memory_the_cycle_made_harder_to_find_is_a_loss() {
    // Only the newest is returned. The cycle merges it into the older of its
    // pair, and then another memory is the newest.
    let corpus = corpus(&[("canoe", "What about the canoe?", 14)]);
    let measured = cycle(&corpus, &profile(0.0, 1.0, 1), Subjects)
        .await
        .unwrap();
    assert_eq!(measured.queries["canoe"], ([1.0; 3], [0.0; 3]));
    assert!(!measured.passed());
    let parsed: toml::Table = toml::from_str(&measured.to_toml("fixture", "default")).unwrap();
    assert_eq!(parsed["passed"].as_bool(), Some(false));
    let moved = &parsed["queries"]["canoe"];
    assert_eq!(moved["before"]["at_5"].as_float(), Some(1.0));
    assert_eq!(moved["after"]["at_5"].as_float(), Some(0.0));
}

#[test]
fn ac5_a_fall_of_the_mean_at_any_depth_is_a_loss() {
    let of = |pairs: &[([f64; 3], [f64; 3])]| Cycle {
        work: BTreeMap::from([("atomize", Work::default())]),
        queries: pairs
            .iter()
            .enumerate()
            .map(|(n, pair)| (format!("q{n}"), *pair))
            .collect(),
    };
    let half = [0.5; 3];
    assert!(of(&[(half, half)]).passed());
    assert!(of(&[(half, [0.5, 0.6, 0.5])]).passed());
    for depth in 0..3 {
        let mut after = [1.0; 3];
        after[depth] = 0.4;
        assert!(!of(&[(half, after)]).passed(), "depth {depth}");
    }
    // A gain at another depth does not make up for it. A gain of another query
    // at the same depth does, because the mean decides.
    assert!(of(&[(half, [0.4; 3]), (half, [0.6; 3])]).passed());
}
