//! The runner, the report and `check`, on a small fixture and a hand-built
//! embedding table (spec 040 FR-001, FR-002, FR-004, FR-005).
//!
//! Nothing here measures retrieval quality: the vectors are written by hand.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::collections::BTreeMap;
use std::fmt::Write as _;

use aicortex_embed::{Billing, EmbeddingProvider, ModelId, Vector};
use aicortex_eval::{Baseline, Comparison, Corpus, Profile, Run, run};
use aicortex_recall::Weights;
use aicortex_types::MemoryId;
use rahi_types::Error;

/// 2026-01-01, the oldest memory of the fixture.
const FIRST: u64 = 1_767_225_600;
const DAY: u64 = 86_400;

const OFFICE_QUERY: &str = "Which city is the office in?";
const PRINTER_QUERY: &str = "Where is the printer?";
const TEAM_QUERY: &str = "What about Ana Silva?";
const NONE_QUERY: &str = "What is my blood type?";

const OFFICE_OLD: &str = "The office is located in Porto.";
const OFFICE_NEW: &str = "The office moved to Lisbon.";
const PRINTER: &str = "The printer lives in room four.";
const TEAM: &str = "Ana Silva is a member of Harbor Guild.";

/// Twelve newer memories that answer nothing, more than recall at 10 holds.
fn distractor(n: u64) -> String {
    format!("Grocery note number {n}: oats and pears.")
}

fn id(n: u64) -> String {
    format!("019b0000-0000-7000-8000-{n:012x}")
}

fn memory_id(n: u64) -> MemoryId {
    MemoryId::parse(&id(n)).unwrap()
}

/// The answers have the highest ids, so that a tie puts them last.
fn corpus() -> Corpus {
    let mut memories = String::from("format = 1\n");
    let mut add = |n: u64, kind: &str, day: u64, text: &str, extra: &str| {
        let _ = write!(
            memories,
            "[[memory]]\nid = \"{}\"\nkind = \"{kind}\"\ncreated = {}\ntext = \"{text}\"\n{extra}",
            id(n),
            FIRST + day * DAY,
        );
    };
    add(0xf0, "observation", 0, OFFICE_OLD, "");
    let supersedes = format!("supersedes = \"{}\"\n", id(0xf0));
    add(0xf1, "correction", 1, OFFICE_NEW, &supersedes);
    add(0xf2, "observation", 2, PRINTER, "title = \"Printer\"\n");
    add(0xf3, "observation", 3, TEAM, "");
    for n in 1..=12 {
        add(n, "observation", 90 + n, &distractor(n), "");
    }

    let mut queries = String::from("format = 1\n");
    let mut judgments = String::from("format = 1\n");
    for (query, category, text, relevant) in [
        ("office", "superseded", OFFICE_QUERY, Some(0xf1)),
        ("printer", "paraphrase", PRINTER_QUERY, Some(0xf2)),
        ("team", "multi_hop", TEAM_QUERY, Some(0xf3)),
        ("blood", "no_answer", NONE_QUERY, None),
    ] {
        let _ = write!(
            queries,
            "[[query]]\nid = \"{query}\"\ncategory = \"{category}\"\norigin = \"authored\"\n\
             text = \"{text}\"\n"
        );
        let grades = relevant.map_or_else(String::new, |n| {
            format!("{{ memory = \"{}\", grade = 3 }}", id(n))
        });
        let _ = write!(
            judgments,
            "[[judgment]]\nquery = \"{query}\"\njudged_by = {{ kind = \"agent\", name = \"fixture\" }}\n\
             judged_on = 2026-12-22\nnote = \"Fixture.\"\ngrades = [{grades}]\n"
        );
    }
    Corpus::parse(&memories, &queries, &judgments).unwrap()
}

/// A vector per known text. An unknown text is an error, so the runner cannot
/// embed something the table did not foresee and go on.
struct Table(BTreeMap<String, [f32; 4]>);

impl Table {
    fn new() -> Self {
        let office = [1.0, 0.0, 0.0, 0.0];
        let printer = [0.0, 1.0, 0.0, 0.0];
        let other = [0.0, 0.0, 1.0, 0.0];
        let blood = [0.0, 0.0, 0.0, 1.0];
        let mut rows = vec![
            (OFFICE_QUERY.to_owned(), office),
            (OFFICE_NEW.to_owned(), office),
            (OFFICE_OLD.to_owned(), office),
            (PRINTER_QUERY.to_owned(), printer),
            (PRINTER.to_owned(), printer),
            (TEAM_QUERY.to_owned(), other),
            (TEAM.to_owned(), other),
            (NONE_QUERY.to_owned(), blood),
        ];
        rows.extend((1..=12).map(|n| (distractor(n), other)));
        Self(rows.into_iter().collect())
    }
}

impl EmbeddingProvider for Table {
    fn id(&self) -> ModelId {
        ModelId::new("hand-built-table").unwrap()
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
                let row = self
                    .0
                    .get(*text)
                    .ok_or_else(|| Error::Validation(format!("no vector for {text:?}")))?;
                Vector::new(row.to_vec())
            })
            .collect()
    }

    fn billing(&self) -> Billing {
        Billing::InProcess
    }
}

async fn measure(profile: &Profile) -> Run {
    run(&corpus(), "fixture", profile, Table::new())
        .await
        .expect("the fixture runs")
}

/// The default profile with other weights.
fn weighted(weights: Weights) -> Profile {
    let mut profile = Profile::standard();
    profile.recall.weights = weights;
    profile
}

/// A baseline as `check` would read it, through its file form.
fn baseline(measured: &Run) -> Baseline {
    let text = Baseline::of(&measured.quality, "fixture-commit", "2026-12-22").to_toml();
    Baseline::parse(&text).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn fr001_two_runs_write_identical_reports() {
    let profile = Profile::standard();
    let first = measure(&profile).await;
    let second = measure(&profile).await;
    let report = first.quality.to_toml();
    assert_eq!(report, second.quality.to_toml());
    assert_eq!(baseline(&first).to_toml(), baseline(&second).to_toml());

    let parsed: toml::Table = toml::from_str(&report).unwrap();
    assert_eq!(parsed["k"].as_integer(), Some(20));
    assert_eq!(parsed["queries_scored"].as_integer(), Some(4));
    let category = parsed["queries"]["blood"]["category"].as_str();
    assert_eq!(category, Some("no_answer"));
    for text in [OFFICE_NEW, PRINTER, OFFICE_QUERY] {
        assert!(!report.contains(text), "the report holds ids only");
    }
    // The superseded memory is never returned (018 B-7).
    assert!(
        !first.quality.queries["office"]
            .returned
            .contains(&memory_id(0xf0))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn fr002_check_fails_on_perturbed_weights_and_passes_unchanged() {
    let accepted = measure(&Profile::standard()).await;
    assert_eq!(accepted.quality.summary.recall_at_10, Some(1.0));
    let accepted = baseline(&accepted);

    let unchanged = measure(&Profile::standard()).await;
    let comparison = Comparison::of(&accepted, &unchanged.quality).unwrap();
    assert!(comparison.passed(), "{comparison:?}");
    assert!(comparison.metrics.is_empty() && comparison.queries.is_empty());

    // Recency alone: the answers are older than its window, so the newer
    // memories push them past the tenth place.
    let perturbed = measure(&weighted(Weights {
        vector: 0.0,
        text: 0.0,
        recency: 1.0,
        graph: 0.0,
    }))
    .await;
    let comparison = Comparison::of(&accepted, &perturbed.quality).unwrap();
    assert!(!comparison.passed());
    let recall = comparison.regressions["recall_at_10"];
    assert_eq!((recall.was, recall.now), (Some(1.0), Some(0.0)));
    assert_eq!(comparison.queries["printer"]["recall_at_10"].now, Some(0.0));
    assert!(!comparison.queries.contains_key("blood"), "it did not move");

    let mut report = perturbed.quality.to_toml();
    report.push_str(&comparison.to_toml());
    let parsed: toml::Table = toml::from_str(&report).unwrap();
    assert_eq!(parsed["comparison"]["passed"].as_bool(), Some(false));
    assert!(parsed["comparison"]["queries"]["printer"].is_table());
}

#[tokio::test(flavor = "multi_thread")]
async fn fr004_the_fixture_completes_in_budget_with_latency_percentiles() {
    let profile = Profile::standard();
    let latency = measure(&profile).await.latency;
    assert!(latency.within_budget(), "{latency:?}");
    assert_eq!(latency.budget, profile.time_budget);
    assert_eq!(
        latency.channels.keys().copied().collect::<Vec<_>>(),
        ["graph", "recency", "text", "vector"]
    );
    for row in latency.channels.values().chain([&latency.fused]) {
        assert!(row.p50 <= row.p95 && row.p95 <= row.p99);
        assert!(row.p99 <= latency.elapsed);
    }
    let parsed: toml::Table = toml::from_str(&latency.to_toml()).unwrap();
    assert!(parsed["fused"]["p95_us"].as_integer().is_some());
    assert!(parsed["vector"]["p99_us"].as_integer().is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn fr005_any_result_scores_zero_for_a_no_answer_query() {
    let measured = measure(&Profile::standard()).await;
    let none = &measured.quality.queries["blood"];
    // Recall has no relevance floor and is not required to abstain (D-7).
    assert!(!none.returned.is_empty());
    assert_eq!(none.scores.no_answer, Some(0.0));
    assert_eq!(measured.quality.summary.no_answer_rate, Some(0.0));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_runner_extracts_entities_for_the_graph_channel() {
    let measured = measure(&weighted(Weights {
        vector: 0.0,
        text: 0.0,
        recency: 0.0,
        graph: 1.0,
    }))
    .await;
    // Only the graph channel scores, and only the memory naming the entity
    // can be reached by it, though its id sorts last on a tie.
    assert_eq!(
        measured.quality.queries["team"].returned.first(),
        Some(&memory_id(0xf3))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_stops_rather_than_measure_less_than_the_corpus() {
    let mut table = Table::new();
    table.0.remove(PRINTER_QUERY);
    let refused = run(&corpus(), "fixture", &Profile::standard(), table).await;
    let error = refused.expect_err("the vector channel could not run");
    assert!(error.to_string().contains("vector channel"), "{error}");
}

/// A vector by keyword, for texts whose chunks no table can list.
struct Keyword;

impl EmbeddingProvider for Keyword {
    fn id(&self) -> ModelId {
        ModelId::new("keyword").unwrap()
    }

    fn dims(&self) -> u16 {
        2
    }

    fn normalized(&self) -> bool {
        true
    }

    async fn embed(&self, batch: &[&str]) -> Result<Vec<Vector>, Error> {
        batch
            .iter()
            .map(|text| {
                let hit = text.contains("printer");
                Vector::new(if hit { vec![1.0, 0.0] } else { vec![0.0, 1.0] })
            })
            .collect()
    }

    fn billing(&self) -> Billing {
        Billing::InProcess
    }
}

/// A long note and a conversation of nine turns that both answer the printer
/// query, in one chunk and one turn. `paragraphs` sizes the note.
fn long_corpus(paragraphs: usize) -> Corpus {
    let filler = |n: usize| format!("Paragraph {n} is about oats. {}", "Pears too. ".repeat(40));
    let mut note: Vec<String> = (0..paragraphs).map(filler).collect();
    note[paragraphs / 2] = format!("The printer lives in room four. {}", "Yes. ".repeat(80));
    let mut memories = String::from("format = 1\n");
    let mut add = |n: u64, text: &str, extra: &str| {
        let _ = write!(
            memories,
            "[[memory]]\nid = \"{}\"\nkind = \"observation\"\ncreated = {}\ntext = \"{text}\"\n{extra}",
            id(n),
            FIRST + n,
        );
    };
    add(1, &note.join("\\n\\n"), "");
    for turn in 1..=9 {
        let text = if turn == 5 {
            "Someone moved the printer to room five.".to_owned()
        } else {
            format!("Turn {turn}: {}", "more about lunch. ".repeat(20))
        };
        let extra = format!("conversation = {{ id = \"standup\", turn = {turn} }}\n");
        add(10 + turn, &text, &extra);
    }
    let query = |id: &str, category: &str, text: &str| {
        format!(
            "[[query]]\nid = \"{id}\"\ncategory = \"{category}\"\norigin = \"authored\"\n\
             text = \"{text}\"\n"
        )
    };
    let queries = format!(
        "format = 1\n{}{}",
        query("printer", "paraphrase", PRINTER_QUERY),
        query("blood", "no_answer", NONE_QUERY),
    );
    let judged = "judged_by = { kind = \"agent\", name = \"fixture\" }\n\
                  judged_on = 2026-12-22\nnote = \"Fixture.\"\n";
    let judgments = format!(
        "format = 1\n[[judgment]]\nquery = \"printer\"\n{judged}\
         grades = [{{ memory = \"{}\", grade = 3 }}, {{ memory = \"{}\", grade = 3 }}]\n\
         [[judgment]]\nquery = \"blood\"\n{judged}grades = []\n",
        id(1),
        id(15),
    );
    Corpus::parse(&memories, &queries, &judgments).unwrap()
}

/// Only the vector channel scores and two results are asked for, so the
/// printer query returns the note and the fifth turn.
async fn deliver(corpus: &Corpus) -> Run {
    let mut profile = weighted(Weights {
        vector: 1.0,
        text: 0.0,
        recency: 0.0,
        graph: 0.0,
    });
    profile.k = 2;
    run(corpus, "fixture", &profile, Keyword).await.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn ac4_the_report_puts_the_evidence_units_side_by_side() {
    let measured = deliver(&long_corpus(12)).await;
    let units = &measured.quality.queries["printer"].evidence;
    let tokens = |unit: &str| units[unit].tokens;
    assert!(tokens("chunk") < tokens("window"), "{units:?}");
    assert!(tokens("window") < tokens("record"), "{units:?}");
    // `auto` is the whole conversation and one chunk of the note.
    assert!(tokens("chunk") < tokens("auto"), "{units:?}");
    assert!(tokens("auto") < tokens("record"), "{units:?}");
    for unit in units.values() {
        assert_eq!((unit.delivered, unit.reduced, unit.dropped), (2, 0, 0));
        assert_eq!(unit.recall, Some(1.0));
    }

    let report = measured.quality.to_toml();
    let parsed: toml::Table = toml::from_str(&report).unwrap();
    let blood = &parsed["queries"]["blood"]["evidence"];
    assert!(blood["record"].get("recall").is_none(), "it is undefined");
    for unit in ["chunk", "window", "record", "auto"] {
        let row = &parsed["queries"]["printer"]["evidence"][unit];
        assert_eq!(row["tokens"].as_float(), Some(tokens(unit) as f64));
        let mean = &parsed["evidence"][unit];
        let sum = row["tokens"].as_float().unwrap() + blood[unit]["tokens"].as_float().unwrap();
        assert_eq!(mean["tokens"].as_float(), Some(sum / 2.0));
        assert_eq!(mean["recall"].as_float(), Some(1.0), "over one query");
    }
    assert!(!report.contains("room four"), "the report holds no text");
    assert_eq!(report, deliver(&long_corpus(12)).await.quality.to_toml());
}

#[tokio::test(flavor = "multi_thread")]
async fn ac4_a_unit_the_budget_made_smaller_is_counted() {
    // The note alone is more than the shipped budget holds.
    let measured = deliver(&long_corpus(60)).await;
    let units = &measured.quality.queries["printer"].evidence;
    assert_eq!((units["chunk"].reduced, units["record"].reduced), (0, 1));
    assert!(units["record"].tokens <= aicortex_recall::delivery::DEFAULT_TOKEN_BUDGET);
    assert_eq!(units["record"].recall, Some(1.0));
}

#[test]
fn a_baseline_that_cannot_judge_a_run_is_refused() {
    let head = "format = 1\ncommit = \"c\"\ndate = \"d\"\ncorpus = \"x\"\n\
                profile = \"default\"\nk = 20\nmodel = \"m\"\n[queries]\n";
    let parse = |rest: &str| Baseline::parse(&format!("{head}{rest}"));
    assert!(parse("[tolerance]\nmrr = 0.01\n[metrics]\nmrr = 1\n").is_ok());
    for value in ["nan", "-0.5", "inf"] {
        let rest = "[tolerance]\nmrr = 0.01\n[metrics]\nmrr = 1.0\n";
        let bad = format!("{head}q = {{ reciprocal_rank = {value} }}\n{rest}");
        assert!(Baseline::parse(&bad).is_err(), "a query value of {value}");
    }
    let good = format!(
        "{head}q = {{ reciprocal_rank = 0.5 }}\n[tolerance]\nmrr = 0.01\n[metrics]\nmrr = 1.0\n"
    );
    assert!(Baseline::parse(&good).is_ok());
    for rest in [
        "[tolerance]\n[metrics]\n",
        "[tolerance]\n[metrics]\nmrr = 1.0\n",
        "[tolerance]\nmrr = -0.1\n[metrics]\nmrr = 1.0\n",
        "[tolerance]\nmrr = 0.1\n[metrics]\nmrr = nan\n",
    ] {
        assert!(parse(rest).is_err(), "{rest:?}");
    }
}
