//! The corpus format and every rule that refuses a corpus (spec 040 B-1,
//! B-8, D-11).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeSet;
use std::path::Path;

use aicortex_eval::{Baseline, Category, Corpus, CorpusError, JudgeKind, Origin};

const MEMORIES: &str = r#"
format = 1

[[memory]]
id = "019b0000-0000-7000-8000-000000000001"
kind = "fact"
created = 100
text = "The office is in Porto."

[[memory]]
id = "019b0000-0000-7000-8000-000000000002"
kind = "correction"
created = 200
title = "Office"
text = "The office moved to Lisbon."
supersedes = "019b0000-0000-7000-8000-000000000001"

[[memory]]
id = "019b0000-0000-7000-8000-000000000003"
kind = "preference"
created = 300
text = "Meetings start at nine."

[[memory]]
id = "019b0000-0000-7000-8000-000000000004"
kind = "preference"
created = 400
text = "Meetings start at ten."
"#;

const QUERIES: &str = r#"
format = 1

[[query]]
id = "office-city"
category = "superseded"
origin = "authored"
text = "Which city is the office in?"

[[query]]
id = "meeting-time"
category = "temporal_preference"
origin = "failure"
text = "When do meetings start?"

[[query]]
id = "bicycle"
category = "no_answer"
origin = "authored"
text = "What colour is the bicycle?"
"#;

const JUDGMENTS: &str = r#"
format = 1

[[judgment]]
query = "office-city"
judged_by = { kind = "agent", name = "drafter" }
judged_on = 2026-12-22
owner_reviewed_on = 2026-12-23
note = "The correction names the current city."
grades = [{ memory = "019b0000-0000-7000-8000-000000000002", grade = 3 }]

[[judgment]]
query = "meeting-time"
judged_by = { kind = "agent", name = "drafter" }
judged_on = 2026-12-22
note = "The newer preference holds."
grades = [
  { memory = "019b0000-0000-7000-8000-000000000003", grade = 0 },
  { memory = "019b0000-0000-7000-8000-000000000004", grade = 3 },
]

[[judgment]]
query = "bicycle"
judged_by = { kind = "owner", name = "owner" }
judged_on = 2026-12-22
note = "No memory mentions a bicycle."
grades = []
"#;

/// The three files with one replacement, which must apply.
fn edited(from: &str, to: &str) -> Result<Corpus, CorpusError> {
    let files = [MEMORIES, QUERIES, JUDGMENTS];
    assert!(
        files.iter().any(|file| file.contains(from)),
        "{from:?} is in no file"
    );
    let [memories, queries, judgments] = files.map(|file| file.replacen(from, to, 1));
    Corpus::parse(&memories, &queries, &judgments)
}

#[track_caller]
fn refused(from: &str, to: &str, expected: &str) {
    let error = edited(from, to).expect_err("the corpus is refused");
    assert!(matches!(error, CorpusError::Invalid(_)), "{error:?}");
    let text = error.to_string();
    assert!(text.contains(expected), "{expected:?} is not in: {text}");
}

#[test]
fn a_valid_corpus_reads_back_what_the_files_say() {
    let corpus = Corpus::parse(MEMORIES, QUERIES, JUDGMENTS).unwrap();
    assert_eq!(corpus.memories().len(), 4);
    let ids: Vec<&str> = corpus.queries().keys().map(String::as_str).collect();
    assert_eq!(ids, ["bicycle", "meeting-time", "office-city"]);

    let office = corpus.queries().get("office-city").unwrap();
    assert_eq!(office.category, Category::Superseded);
    assert_eq!(office.judgment.judged_by.kind, JudgeKind::Agent);
    assert_eq!(office.judgment.judged_on.to_string(), "2026-12-22");
    assert_eq!(
        office.judgment.grades.values().copied().collect::<Vec<_>>(),
        [3]
    );
    let meeting = corpus.queries().get("meeting-time").unwrap();
    assert_eq!(meeting.origin, Origin::Failure);

    // An agent's unreviewed draft is named; the owner's own judgment is not.
    assert_eq!(corpus.unreviewed(), ["meeting-time"]);
    assert_eq!(
        corpus.uncovered(),
        [
            Category::ExactLookup,
            Category::Paraphrase,
            Category::MultiHop,
            Category::Negation,
        ]
    );
}

#[test]
fn the_order_of_entries_does_not_matter() {
    let (head, bicycle) = QUERIES.split_at(QUERIES.rfind("[[query]]").unwrap());
    let moved = head.replacen("format = 1", &format!("format = 1\n{bicycle}"), 1);
    assert_eq!(
        Corpus::parse(MEMORIES, &moved, JUDGMENTS),
        Corpus::parse(MEMORIES, QUERIES, JUDGMENTS),
    );
}

#[test]
fn an_unknown_key_or_word_is_not_the_documented_shape() {
    for (from, to) in [
        ("owner_reviewed_on", "owner_reviewd_on"),
        ("title = ", "titel = "),
        ("origin = \"authored\"\n", ""),
        ("\"no_answer\"", "\"unanswerable\""),
        ("kind = \"fact\"", "kind = \"rumour\""),
        ("kind = \"owner\"", "kind = \"model\""),
        ("grade = 3", "grade = -1"),
        ("created = 100", "created = \"yesterday\""),
    ] {
        let error = edited(from, to).expect_err(to);
        assert!(matches!(error, CorpusError::Shape { .. }), "{to}: {error}");
    }
}

#[test]
fn memories_are_checked() {
    refused("format = 1", "format = 2", "2 is not supported");
    refused("-7000-", "-4000-", "not a UUIDv7");
    refused("\"The office is in Porto.\"", "\" \"", "text is empty");
    refused(
        "Meetings start at ten.",
        " Meetings start  at nine.",
        "same text as",
    );
    refused(
        "id = \"019b0000-0000-7000-8000-000000000004\"",
        "id = \"019b0000-0000-7000-8000-000000000003\"",
        "the id is used twice",
    );
    refused(
        "supersedes = \"019b0000-0000-7000-8000-000000000001\"",
        "supersedes = \"019b0000-0000-7000-8000-000000000009\"",
        "which is absent",
    );
    refused("created = 200", "created = 100", "which is not older");
    refused(
        "text = \"Meetings start at nine.\"",
        "text = \"Meetings start at nine.\"\nsupersedes = \"019b0000-0000-7000-8000-000000000001\"",
        "already does",
    );
}

#[test]
fn queries_and_judgments_must_match_one_to_one() {
    refused("id = \"bicycle\"", "id = \"Bicycle\"", "lowercase letters");
    refused(
        "id = \"bicycle\"",
        "id = \"meeting-time\"",
        "the id is used twice",
    );
    refused("What colour is the bicycle?", "", "text is empty");
    refused(
        "query = \"bicycle\"",
        "query = \"tricycle\"",
        "no such query",
    );
    refused(
        "query = \"bicycle\"",
        "query = \"tricycle\"",
        "bicycle: the query has no judgment",
    );
    refused(
        "query = \"bicycle\"",
        "query = \"office-city\"",
        "judged twice",
    );
}

#[test]
fn judgments_are_checked() {
    refused("No memory mentions a bicycle.", "", "note is empty");
    refused("name = \"owner\"", "name = \"\"", "judged_by.name is empty");
    refused("grade = 3", "grade = 4", "above 3");
    refused("2026-12-23", "2026-12-21", "reviewed before");
    refused("2026-12-23", "2026-12-23T10:00:00Z", "not a day");
    refused(
        "000000000003\", grade = 0",
        "000000000009\", grade = 0",
        "which is absent",
    );
    refused(
        "000000000003\", grade = 0",
        "000000000004\", grade = 0",
        "twice",
    );
    refused(
        "000000000003\", grade = 0",
        "000000000001\", grade = 1",
        "relevant but superseded",
    );
}

#[test]
fn a_query_must_test_what_its_category_says() {
    refused(
        "grades = []",
        "grades = [{ memory = \"019b0000-0000-7000-8000-000000000003\", grade = 1 }]",
        "a memory is relevant",
    );
    refused("\"no_answer\"", "\"negation\"", "no memory is relevant");
    refused(
        "000000000002\", grade = 3",
        "000000000004\", grade = 3",
        "no relevant memory supersedes",
    );
    // The older one graded higher, graded the same, or alone.
    let temporal = "the newest graded highest";
    refused("created = 300", "created = 500", temporal);
    refused("created = 300", "created = 400", temporal);
    refused("grade = 0", "grade = 3", temporal);
    refused(
        "  { memory = \"019b0000-0000-7000-8000-000000000003\", grade = 0 },\n",
        "",
        temporal,
    );
}

#[test]
fn every_problem_is_reported_in_file_order() {
    let error = Corpus::parse(
        &MEMORIES.replacen("The office is in Porto.", "", 1),
        &QUERIES.replacen("What colour is the bicycle?", "", 1),
        &JUDGMENTS.replacen("No memory mentions a bicycle.", "", 1),
    )
    .unwrap_err();
    let CorpusError::Invalid(problems) = error else {
        panic!("{error:?}");
    };
    assert_eq!(
        problems,
        [
            "memories.toml: 019b0000-0000-7000-8000-000000000001: text is empty",
            "queries.toml: bicycle: text is empty",
            "judgments.toml: bicycle: note is empty",
        ]
    );
}

#[test]
fn a_corpus_loads_from_its_directory() {
    let directory = Path::new(env!("CARGO_TARGET_TMPDIR")).join("eval-corpus-load");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("memories.toml"), MEMORIES).unwrap();
    std::fs::write(directory.join("queries.toml"), QUERIES).unwrap();
    std::fs::write(directory.join("judgments.toml"), JUDGMENTS).unwrap();
    assert_eq!(
        Corpus::load(&directory),
        Corpus::parse(MEMORIES, QUERIES, JUDGMENTS)
    );
    std::fs::remove_file(directory.join("queries.toml")).unwrap();
    let error = Corpus::load(&directory).unwrap_err();
    assert!(
        matches!(&error, CorpusError::Read { path, .. } if path.ends_with("queries.toml")),
        "{error:?}"
    );
}

/// B-1, B-5, B-8, D-22: the committed corpus covers every kind of query, the
/// owner reviewed each judgment, and the baseline is about these queries.
#[test]
fn the_committed_corpus_can_carry_its_baseline() {
    let eval = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../eval");
    let corpus = Corpus::load(&eval.join("golden/team")).unwrap();
    assert_eq!(corpus.uncovered(), []);
    assert_eq!(corpus.unreviewed(), Vec::<&str>::new());

    let text = std::fs::read_to_string(eval.join("baselines/default.toml")).unwrap();
    let baseline = Baseline::parse(&text).unwrap();
    assert_eq!(
        (baseline.corpus.as_str(), baseline.profile.as_str()),
        ("team", "default")
    );
    let measured: BTreeSet<_> = baseline.queries.keys().collect();
    assert_eq!(measured, corpus.queries().keys().collect());
}

#[test]
fn a_conversation_turn_is_read_and_belongs_to_one_memory() {
    let turn = "text = \"Meetings start at nine.\"\nconversation = { id = \"standup\", turn = 2 }";
    let corpus = edited("text = \"Meetings start at nine.\"", turn).unwrap();
    let turns: Vec<(&str, u32)> = corpus
        .memories()
        .values()
        .filter_map(|memory| memory.conversation.as_ref())
        .map(|reference| (reference.id.as_str(), reference.turn))
        .collect();
    assert_eq!(turns, [("standup", 2)]);

    let second = "text = \"Meetings start at ten.\"\nconversation = { id = \"standup\", turn = 2 }";
    let memories = MEMORIES
        .replacen("text = \"Meetings start at nine.\"", turn, 1)
        .replacen("text = \"Meetings start at ten.\"", second, 1);
    let error = Corpus::parse(&memories, QUERIES, JUDGMENTS).expect_err("one turn, two memories");
    assert!(error.to_string().contains("is the same turn as"), "{error}");
}
