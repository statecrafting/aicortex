//! The external benchmark adapter (spec 040 B-9, FR-006), on a fixture written
//! by hand in LongMemEval's layout. The provider is a table of words, so
//! nothing here uses a model or the network.

#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use aicortex_embed::{Billing, EmbeddingProvider, ModelId, Vector};
use aicortex_eval::Profile;
use aicortex_eval::external::{External, Suite, run};
use rahi_types::Error;
use ring::digest::{SHA256, digest};
use serde_json::{Value, json};

/// One dimension per subject. A text is about the first it names, or the last.
const WORDS: [&str; 5] = ["tea", "bicycle", "rain", "harbour", "zebra"];

struct Words;

impl EmbeddingProvider for Words {
    fn id(&self) -> ModelId {
        ModelId::new("words@1").unwrap()
    }

    fn dims(&self) -> u16 {
        5
    }

    fn normalized(&self) -> bool {
        true
    }

    fn billing(&self) -> Billing {
        Billing::InProcess
    }

    async fn embed(&self, batch: &[&str]) -> Result<Vec<Vector>, Error> {
        let one = |text: &&str| {
            let text = text.to_lowercase();
            let subject = WORDS.iter().find(|word| text.contains(**word));
            let on = |word| Some(word) == subject.or(WORDS.last());
            Vector::new(
                WORDS
                    .iter()
                    .map(|word| f32::from(u8::from(on(word))))
                    .collect(),
            )
        };
        batch.iter().map(one).collect()
    }
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../eval")
}

fn fixture() -> Vec<u8> {
    std::fs::read(root().join("external/miniature/data.json")).unwrap()
}

/// A suite that pins `data`, in a directory of its own.
fn suite_of(data: &[u8]) -> Suite {
    let dir = tempfile::tempdir().unwrap();
    let mut hex = String::new();
    for byte in digest(&SHA256, data).as_ref() {
        write!(hex, "{byte:02x}").unwrap();
    }
    let held = std::fs::read_to_string(root().join("external/miniature/suite.toml")).unwrap();
    let (head, _) = held.split_once("sha256 = ").unwrap();
    let suite = dir.path().join("external/miniature");
    std::fs::create_dir_all(&suite).unwrap();
    std::fs::write(
        suite.join("suite.toml"),
        format!("{head}sha256 = \"{hex}\"\n"),
    )
    .unwrap();
    Suite::load(dir.path(), "miniature").unwrap()
}

async fn measure(data: &[u8]) -> External {
    let suite = suite_of(data);
    let dataset = suite.admit(data).unwrap();
    run(&suite, &dataset, &Profile::standard(), Words)
        .await
        .unwrap()
}

/// FR-006: only the pinned file is read, down to the last byte.
#[test]
fn fr006_a_file_with_another_digest_is_refused() {
    let suite = Suite::load(&root(), "miniature").unwrap();
    let mut data = fixture();
    assert!(suite.admit(&data).is_ok());
    data.push(b' ');
    let error = suite.admit(&data).unwrap_err();
    assert!(error.message().contains("does not pin"), "{error}");
    // The fixture is no file of the reference suite either.
    let reference = Suite::load(&root(), "longmemeval").unwrap();
    assert!(reference.admit(&fixture()).is_err());
    // A suite is what its directory is called.
    let dir = tempfile::tempdir().unwrap();
    let other = dir.path().join("external/other");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::copy(
        root().join("external/miniature/suite.toml"),
        other.join("suite.toml"),
    )
    .unwrap();
    assert!(Suite::load(dir.path(), "other").is_err());
    assert_eq!(reference.licence, "MIT");
    assert_eq!(reference.licence_read_on.to_string(), "2026-10-29");
}

/// FR-006: the retrieval metrics over the fixture, with no network. Each
/// question sees its own sessions only, and the one without an answer is not
/// asked.
#[tokio::test(flavor = "multi_thread")]
async fn fr006_the_fixture_reports_its_retrieval_metrics() {
    let suite = Suite::load(&root(), "miniature").unwrap();
    let dataset = suite.admit(&fixture()).unwrap();
    let measured = run(&suite, &dataset, &Profile::standard(), Words)
        .await
        .unwrap();
    assert_eq!(measured.skipped, 1);
    assert_eq!(
        measured.questions.keys().collect::<Vec<_>>(),
        ["mini-1", "mini-2"]
    );
    assert_eq!(measured.questions["mini-1"].returned, ["tea", "rain"]);
    let mut second = measured.questions["mini-2"].returned.clone();
    let found: Vec<String> = second.drain(..2).collect();
    assert!(found.contains(&"chain".to_owned()) && found.contains(&"bell".to_owned()));
    // The two sessions with the same words are one memory, and both are found.
    assert_eq!(second, ["rain", "rain-again"]);
    assert_eq!(measured.imported.sessions, 6);
    assert_eq!(measured.imported.memories, 5);
    assert_eq!(measured.imported.merged, 1);
    assert_eq!(measured.imported.not_admitted, 0);

    let metrics = measured.metrics();
    for (name, value) in [
        ("recall_at_5", 1.0),
        ("recall_all_at_5", 1.0),
        ("recall_any_at_20", 1.0),
        ("mrr", 1.0),
        ("ndcg_at_10", 1.0),
        ("precision_at_5", 0.3),
    ] {
        assert!((metrics[name] - value).abs() < 1e-9, "{name}: {metrics:?}");
    }

    let report = measured.to_toml("0123abcd");
    let table: toml::Table = toml::from_str(&report).unwrap();
    for (name, value) in [
        ("suite", "miniature"),
        ("version", "1"),
        ("file", "data.json"),
        ("commit", "0123abcd"),
        ("model", "words@1"),
    ] {
        assert_eq!(table[name].as_str(), Some(value), "{name}");
    }
    assert_eq!(table["sha256"].as_str().unwrap().len(), 64);
    assert_eq!(table["asked"].as_integer(), Some(2));
    assert_eq!(table["skipped_without_an_answer"].as_integer(), Some(1));
    assert_eq!(table["imported"]["merged"].as_integer(), Some(1));
    assert_eq!(
        table["types"]["multi-session"]["asked"].as_integer(),
        Some(1)
    );
    let of_kind = table["types"]["single-session-user"].as_table().unwrap();
    assert_eq!(of_kind["asked"].as_integer(), Some(1));
    assert_eq!(of_kind["precision_at_5"].as_float(), Some(0.2));
    assert!(table["configuration"]["weights"]["text"].is_float());
    assert!(!report.contains("kettle"), "the report quotes the suite");
    assert!(
        !report.contains("Where do I"),
        "the report quotes the suite"
    );

    let again = run(&suite, &dataset, &Profile::standard(), Words)
        .await
        .unwrap();
    assert_eq!(again.to_toml("0123abcd"), report);
}

fn session(text: &str) -> Value {
    json!([{ "role": "user", "content": text }])
}

fn entry(id: &str, question: &str, sessions: &[(&str, Value)], evidence: &[&str]) -> Value {
    json!({
        "question_id": id,
        "question_type": "made-up",
        "question": question,
        "answer": 3,
        "question_date": "2026/01/01 (Thu) 09:00",
        "haystack_session_ids": sessions.iter().map(|s| s.0).collect::<Vec<_>>(),
        "haystack_dates": vec!["2026/02/01 (Sun) 09:00"; sessions.len()],
        "haystack_sessions": sessions.iter().map(|s| &s.1).collect::<Vec<_>>(),
        "answer_session_ids": evidence,
    })
}

/// A session that is too long for one memory is held by several and returned
/// once. Evidence that is not found lowers the recall, and all-or-nothing is
/// told from any.
#[tokio::test(flavor = "multi_thread")]
async fn b9_a_long_session_is_one_result_and_missing_evidence_counts() {
    let mut long = String::new();
    for n in 0..1500 {
        writeln!(
            long,
            "Line {n} of the harbour log says calm sea and light wind."
        )
        .unwrap();
    }
    assert!(long.len() > 64 * 1024);
    // A session without a turn has nothing to store.
    let sessions = [
        ("log", session(&long)),
        ("tea", session("Tea is on the shelf.")),
        ("silent", json!([])),
    ];
    let data = json!([entry(
        "long",
        "What does the harbour log say?",
        &sessions,
        &["log", "never-there"]
    )]);
    let measured = measure(data.to_string().as_bytes()).await;
    assert_eq!(measured.imported.sessions, 3);
    assert_eq!(measured.imported.not_admitted, 1);
    assert_eq!(measured.imported.memories, 3);
    assert_eq!(measured.questions["long"].returned, ["log", "tea"]);
    let metrics = measured.metrics();
    for (name, value) in [
        ("recall_at_5", 0.5),
        ("recall_all_at_5", 0.0),
        ("recall_any_at_5", 1.0),
    ] {
        assert!((metrics[name] - value).abs() < 1e-9, "{name}: {metrics:?}");
    }
}

/// A file that has the pinned digest and not the layout is refused, and so is
/// one that asks nothing.
#[tokio::test(flavor = "multi_thread")]
async fn b9_a_file_that_measures_nothing_is_refused() {
    let sessions = [("tea", session("Tea is on the shelf."))];
    let good = entry("one", "Where is the tea?", &sessions, &["tea"]);
    let mut uneven = good.clone();
    uneven["haystack_dates"] = json!([]);
    let mut undated = good.clone();
    undated["question_date"] = json!("yesterday");
    for broken in [json!({}), json!([{}]), json!([uneven]), json!([undated])] {
        let data = broken.to_string();
        assert!(suite_of(data.as_bytes()).admit(data.as_bytes()).is_err());
    }
    let unanswered = entry("one_abs", "Where is the coffee?", &sessions, &["tea"]);
    for (data, because) in [
        (json!([unanswered]), "asks nothing"),
        (json!([good, good]), "is there twice"),
    ] {
        let data = data.to_string();
        let suite = suite_of(data.as_bytes());
        let dataset = suite.admit(data.as_bytes()).unwrap();
        let error = run(&suite, &dataset, &Profile::standard(), Words)
            .await
            .unwrap_err();
        assert!(error.message().contains(because), "{error}");
    }
}
