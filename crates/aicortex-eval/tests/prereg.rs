//! Preregistered confirmation (spec 040 B-10, FR-007), on histories made in a
//! temporary repository.

#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;

use aicortex_eval::prereg::{Preregistration, SealedSet, Verdict, append, registered};
use aicortex_eval::{Quality, QueryScores, Summary};
use aicortex_recall::Weights;

const OTHER: &str = "sha256:0000000000000000000000000000000000000000000000000000000000000000";

const MEMORIES: &str = "format = 1
[[memory]]
id = \"019b0000-0000-7000-8000-000000000001\"
kind = \"observation\"
created = 1767225600
text = \"The office is in Lisbon.\"
";
const QUERIES: &str = "format = 1
[[query]]
id = \"office\"
category = \"paraphrase\"
origin = \"authored\"
text = \"Which city is the office in?\"
[[query]]
id = \"blood\"
category = \"no_answer\"
origin = \"authored\"
text = \"What is my blood type?\"
";
const JUDGMENTS: &str = "format = 1
[[judgment]]
query = \"office\"
judged_by = { kind = \"agent\", name = \"fixture\" }
judged_on = 2026-12-22
owner_reviewed_on = 2026-12-23
note = \"Fixture.\"
grades = [{ memory = \"019b0000-0000-7000-8000-000000000001\", grade = 3 }]
[[judgment]]
query = \"blood\"
judged_by = { kind = \"agent\", name = \"fixture\" }
judged_on = 2026-12-22
owner_reviewed_on = 2026-12-23
note = \"Fixture.\"
grades = []
";

/// The text of a preregistration for the set with `digest`.
fn text(digest: &str) -> String {
    format!(
        "format = 1
hypothesis = \"Less weight on words finds more.\"
metric = \"recall_at_10\"
sample_size = 1
headroom = 0.2
[set]
name = \"fixture\"
digest = \"{digest}\"
[rule]
pass_at = 0.1
fail_at = 0.0
[baseline]
profile = \"default\"
[candidate]
profile = \"default\"
weights = {{ text = 0.6 }}
"
    )
}

/// A repository with a branch `main` and an evaluation root, and a sealed set
/// outside it.
struct Fixture {
    dir: tempfile::TempDir,
    /// The moment every commit claims.
    claimed: Cell<&'static str>,
}

impl Fixture {
    fn new() -> Self {
        let fixture = Self {
            dir: tempfile::tempdir().unwrap(),
            claimed: Cell::new("2040-01-01T00:00:00Z"),
        };
        std::fs::create_dir_all(fixture.root().join("prereg")).unwrap();
        let set = fixture.set();
        std::fs::create_dir_all(&set).unwrap();
        for (name, text) in [
            ("memories.toml", MEMORIES),
            ("queries.toml", QUERIES),
            ("judgments.toml", JUDGMENTS),
        ] {
            std::fs::write(set.join(name), text).unwrap();
        }
        fixture.git(&["init", "-q", "-b", "main"]);
        fixture.commit("start");
        fixture
    }

    fn repository(&self) -> PathBuf {
        self.dir.path().join("repository")
    }

    fn root(&self) -> PathBuf {
        self.repository().join("eval")
    }

    fn set(&self) -> PathBuf {
        self.dir.path().join("sealed")
    }

    fn git(&self, arguments: &[&str]) {
        let output = Command::new("git")
            .arg("-C")
            .arg(self.repository())
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(arguments)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env("GIT_AUTHOR_DATE", self.claimed.get())
            .env("GIT_COMMITTER_DATE", self.claimed.get())
            .output()
            .unwrap();
        assert!(output.status.success(), "git {arguments:?}: {output:?}");
    }

    fn commit(&self, message: &str) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", message]);
    }

    fn write(&self, name: &str, text: &str) {
        std::fs::write(self.file(name), text).unwrap();
    }

    fn file(&self, name: &str) -> PathBuf {
        self.root().join("prereg").join(format!("{name}.toml"))
    }

    fn digest(&self) -> String {
        SealedSet::load(&self.set()).unwrap().digest
    }

    /// Why a run for `name` is refused, or nothing when it is allowed.
    fn refusal(&self, name: &str) -> String {
        registered(&self.root(), "main", name)
            .err()
            .map(|error| error.message().to_owned())
            .unwrap_or_default()
    }

    #[track_caller]
    fn refused(&self, name: &str, because: &str) {
        let reason = self.refusal(name);
        assert!(reason.contains(because), "{name}: {reason:?}");
    }

    /// Record a run for `name`, as `confirm` leaves it, and commit that.
    fn record(&self, name: &str) {
        append(&self.root(), name, "\n[outcome]\nverdict = \"fail\"\n").unwrap();
        self.commit("record");
    }
}

/// FR-007: a run is made once for a preregistration, and what comes later
/// does not take the record back.
#[test]
fn fr007_a_second_run_of_a_preregistration_is_refused() {
    let fixture = Fixture::new();
    fixture.write("one", &text(&fixture.digest()));
    fixture.refused("one", "is not committed on main");
    fixture.commit("register");
    let (_, standing) = registered(&fixture.root(), "main", "one").unwrap();
    assert_eq!(standing.tip, standing.head);
    assert_eq!(standing.tip.len(), 40);

    // Before the record is committed, the working copy tells.
    append(&fixture.root(), "one", "\n[outcome]\nverdict = \"fail\"\n").unwrap();
    fixture.refused("one", "differs from main");
    fixture.commit("record");
    fixture.refused("one", "already been run");

    // Neither rewriting the file nor removing it and adding it again helps.
    fixture.write("one", &text(&fixture.digest()));
    fixture.commit("rewrite");
    fixture.refused("one", "already been run");
    std::fs::remove_file(fixture.file("one")).unwrap();
    fixture.commit("remove");
    fixture.refused("one", "already been run");
    fixture.write("one", &text(&fixture.digest()));
    fixture.commit("again");
    fixture.refused("one", "already been run");
}

/// FR-007: a preregistration that came after the first run of its set is
/// refused, whatever it is called. One that was there before is not.
#[test]
fn fr007_a_preregistration_after_the_sets_first_run_is_refused() {
    let fixture = Fixture::new();
    fixture.write("first", &text(&fixture.digest()));
    fixture.write("early", &text(&fixture.digest()));
    fixture.write("changed", &text(&fixture.digest()));
    fixture.commit("register");
    fixture.record("first");
    fixture.write("late", &text(&fixture.digest()));
    fixture.write("another-set", &text(OTHER));
    fixture.write(
        "changed",
        &text(&fixture.digest()).replace("pass_at = 0.1", "pass_at = 0.05"),
    );
    fixture.commit("later");

    assert_eq!(fixture.refusal("early"), "");
    assert_eq!(fixture.refusal("another-set"), "");
    fixture.refused("late", "after the first run of its set");
    fixture.refused("changed", "after the first run of its set");

    // A second run of the set does not move the first.
    fixture.record("early");
    fixture.refused("late", "after the first run of its set");

    // One that was taken away and came back counts from its return.
    let fixture = Fixture::new();
    fixture.write("first", &text(&fixture.digest()));
    fixture.write("back", &text(&fixture.digest()));
    fixture.commit("register");
    std::fs::remove_file(fixture.file("back")).unwrap();
    fixture.commit("remove");
    fixture.record("first");
    fixture.write("back", &text(&fixture.digest()));
    fixture.commit("return");
    fixture.refused("back", "after the first run of its set");

    // Nor may it come in the commit of the record itself.
    let fixture = Fixture::new();
    fixture.write("first", &text(&fixture.digest()));
    fixture.commit("register");
    fixture.write("beside", &text(&fixture.digest()));
    fixture.record("first");
    fixture.refused("beside", "after the first run of its set");
}

/// B-10: the branch's own history decides. What a side branch did counts from
/// the merge that brought it.
#[test]
fn b10_only_the_first_parent_history_of_the_branch_counts() {
    let fixture = Fixture::new();
    fixture.write("first", &text(&fixture.digest()));
    fixture.commit("register");
    fixture.git(&["switch", "-q", "-c", "side"]);
    fixture.write("late", &text(&fixture.digest()));
    fixture.commit("register late, on the side");
    fixture.refused("late", "is not committed on main");
    fixture.git(&["switch", "-q", "main"]);
    fixture.record("first");
    fixture.git(&["merge", "-q", "--no-ff", "-m", "merge", "side"]);
    fixture.refused("late", "after the first run of its set");

    // A run counts from the merge that brought its record, however early the
    // record claims to be.
    let fixture = Fixture::new();
    fixture.write("first", &text(&fixture.digest()));
    fixture.commit("register");
    fixture.git(&["switch", "-q", "-c", "side"]);
    fixture.claimed.set("2001-01-01T00:00:00Z");
    fixture.record("first");
    fixture.git(&["switch", "-q", "main"]);
    fixture.claimed.set("2040-01-01T00:00:00Z");
    fixture.write("before-the-merge", &text(&fixture.digest()));
    fixture.commit("register on main");
    fixture.git(&["merge", "-q", "--no-ff", "-m", "merge", "side"]);
    assert_eq!(fixture.refusal("before-the-merge"), "");

    // A record that came by a merge is a record.
    let fixture = Fixture::new();
    fixture.write("first", &text(&fixture.digest()));
    fixture.commit("register");
    fixture.git(&["switch", "-q", "-c", "side"]);
    fixture.record("first");
    fixture.git(&["switch", "-q", "main"]);
    fixture.commit("something else");
    assert_eq!(fixture.refusal("first"), "");
    fixture.git(&["merge", "-q", "--no-ff", "-m", "merge", "side"]);
    fixture.git(&["branch", "-q", "-D", "side"]);
    fixture.refused("first", "already been run");
}

/// A history that is cut off could hide a run.
#[test]
fn b10_a_shallow_clone_is_refused() {
    let fixture = Fixture::new();
    fixture.write("one", &text(&fixture.digest()));
    fixture.commit("register");
    fixture.commit("later");
    let clone = fixture.dir.path().join("clone");
    let from = format!("file://{}", fixture.repository().display());
    let to = clone.display().to_string();
    fixture.git(&["clone", "-q", "--depth", "1", &from, &to]);
    let error = registered(&clone.join("eval"), "main", "one").unwrap_err();
    assert!(error.message().contains("shallow"), "{error}");
    assert!(registered(&fixture.root(), "main", "one").is_ok());
    assert!(registered(&fixture.root(), "no-such-branch", "one").is_err());
}

/// FR-007: another digest, and a sample that is not the registered one.
#[test]
fn fr007_a_set_that_is_not_the_registered_one_is_refused() {
    let fixture = Fixture::new();
    let set = SealedSet::load(&fixture.set()).unwrap();
    let parse = |text: String| Preregistration::parse(&text).unwrap();
    parse(text(&set.digest)).admits(&set).unwrap();
    let larger = text(&set.digest).replace("sample_size = 1", "sample_size = 2");
    let error = parse(larger).admits(&set).unwrap_err();
    assert!(error.message().contains("1 queries"), "{error}");
    // One of the two queries has no answer, and only this metric is about it.
    let unanswered = text(&set.digest).replace("recall_at_10", "no_answer_rate");
    parse(unanswered).admits(&set).unwrap();

    // One byte more in any of the files.
    for name in ["memories.toml", "queries.toml", "judgments.toml"] {
        let path = fixture.set().join(name);
        let was = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, format!("{was}\n")).unwrap();
        let changed = SealedSet::load(&fixture.set()).unwrap();
        let error = parse(text(&set.digest)).admits(&changed).unwrap_err();
        assert!(error.message().contains("digest"), "{name}: {error}");
        std::fs::write(&path, was).unwrap();
    }
    assert_eq!(fixture.digest(), set.digest);
}

/// D-11: a set decides nothing before the owner has reviewed its judgments.
#[test]
fn b10_a_set_with_an_unreviewed_judgment_is_refused() {
    let fixture = Fixture::new();
    let path = fixture.set().join("judgments.toml");
    let one = JUDGMENTS.replacen("owner_reviewed_on = 2026-12-23\n", "", 1);
    std::fs::write(path, one).unwrap();
    let set = SealedSet::load(&fixture.set()).unwrap();
    let parsed = Preregistration::parse(&text(&set.digest)).unwrap();
    let error = parsed.admits(&set).unwrap_err();
    assert!(error.message().contains("not reviewed 1 of"), "{error}");
}

/// A result whose mean recall at 10 is `value`.
fn quality(value: Option<f64>) -> Quality {
    let scores = QueryScores {
        recall_at_5: Some(0.0),
        recall_at_10: value,
        recall_at_20: Some(1.0),
        precision_at_5: None,
        reciprocal_rank: None,
        ndcg_at_10: None,
        no_answer: None,
        truncated: false,
    };
    Quality {
        corpus: "fixture".to_owned(),
        profile: "default".to_owned(),
        k: 20,
        model: "table@1".to_owned(),
        dims: 4,
        clock: 0,
        weights: Weights {
            vector: 1.0,
            text: 1.0,
            recency: 1.0,
            graph: 1.0,
        },
        summary: Summary::of(&BTreeMap::from([("q".to_owned(), scores)])),
        queries: BTreeMap::new(),
    }
}

/// B-10: the registered rule, and nothing else, says what a result means.
#[test]
fn b10_the_rule_maps_a_result_to_pass_fail_or_inconclusive() {
    let parsed = Preregistration::parse(&text(OTHER)).unwrap();
    for (was, now, verdict) in [
        (0.5, 0.75, Verdict::Pass),
        // A gain of exactly what was asked, which is not exact in binary.
        (0.7, 0.8, Verdict::Pass),
        (0.5, 0.59, Verdict::Inconclusive),
        (0.5, 0.5, Verdict::Fail),
        (0.5, 0.25, Verdict::Fail),
        // Nothing could have gained 0.1 here, so nothing failed to.
        (0.95, 0.95, Verdict::Inconclusive),
        (0.95, 0.5, Verdict::Inconclusive),
        (0.9, 1.0, Verdict::Pass),
        (0.9, 0.9, Verdict::Fail),
    ] {
        let outcome = parsed.judge(&quality(Some(was)), &quality(Some(now)));
        assert_eq!(outcome.unwrap().verdict, verdict, "{was} -> {now}");
    }
    assert!(parsed.judge(&quality(None), &quality(Some(1.0))).is_err());
    assert!(parsed.judge(&quality(Some(1.0)), &quality(None)).is_err());
}

/// B-10: the outcome is appended, a fail too, and the file is then a record.
#[test]
fn b10_an_outcome_is_appended_and_read_back_as_a_record() {
    let fixture = Fixture::new();
    fixture.write("one", &text(&fixture.digest()));
    fixture.commit("register");
    let (parsed, standing) = registered(&fixture.root(), "main", "one").unwrap();
    let outcome = parsed
        .judge(&quality(Some(0.5)), &quality(Some(0.25)))
        .unwrap();
    append(
        &fixture.root(),
        "one",
        &outcome.to_toml("2027-01-02", &standing),
    )
    .unwrap();

    let held = std::fs::read_to_string(fixture.file("one")).unwrap();
    assert!(held.starts_with(&text(&fixture.digest())));
    let table: toml::Table = toml::from_str(&held).unwrap();
    let record = table["outcome"].as_table().unwrap();
    for (name, value) in [
        ("verdict", "fail"),
        ("date", "2027-01-02"),
        ("commit", &standing.head),
        ("branch_commit", &standing.tip),
        ("metric", "recall_at_10"),
        ("model", "table@1"),
    ] {
        assert_eq!(record[name].as_str(), Some(value), "{name}");
    }
    assert_eq!(record["baseline"].as_float(), Some(0.5));
    assert_eq!(record["candidate"].as_float(), Some(0.25));
    assert_eq!(record.len(), 8, "two means, and nothing of a query");

    fixture.commit("record");
    fixture.refused("one", "already been run");
}

/// B-10: a preregistration that cannot be decided on is refused.
#[test]
fn b10_a_preregistration_says_all_it_has_to() {
    assert!(Preregistration::parse(&text(OTHER)).is_ok());
    for (was, now) in [
        ("format = 1", "format = 2"),
        ("Less weight on words finds more.", " "),
        ("recall_at_10", "truncation_rate"),
        ("sample_size = 1", "sample_size = 0"),
        ("sha256:0", "sha256:A"),
        ("sha256:0", "sha256:"),
        ("sha256:", "md5:"),
        ("headroom = 0.2", "headroom = 0.05"),
        ("headroom = 0.2", "headroom = 1.5"),
        ("headroom = 0.2\n", ""),
        ("fail_at = 0.0", "fail_at = 0.1"),
        ("fail_at = 0.0", "fail_at = nan"),
        ("pass_at = 0.1", "pass_at = nan"),
        ("text = 0.6", "text = 0.8"),
        ("text = 0.6", "txet = 0.6"),
        (
            "[candidate]\nprofile = \"default\"",
            "[candidate]\nprofile = \"none\"",
        ),
    ] {
        let changed = text(OTHER).replace(was, now);
        assert_ne!(changed, text(OTHER), "{was}");
        assert!(Preregistration::parse(&changed).is_err(), "{was} -> {now}");
    }
    let run = format!("{}\n[outcome]\nverdict = \"pass\"\n", text(OTHER));
    assert!(Preregistration::parse(&run).is_err());
}

/// The candidate differs from the baseline in what was registered.
#[test]
fn b10_a_configuration_is_a_profile_and_its_changes() {
    let changed = text(OTHER).replace(
        "weights = { text = 0.6 }",
        "weights = { text = 0.6 }\nrank_constant = 30\noverfetch = 6\n\
         recency_half_life_secs = 60\nimportance_span = 0.1",
    );
    let parsed = Preregistration::parse(&changed).unwrap();
    let was = parsed.baseline().profile("baseline").unwrap();
    let now = parsed.candidate().profile("candidate").unwrap();
    assert_eq!(
        (was.name.as_str(), now.name.as_str()),
        ("baseline", "candidate")
    );
    let mut expected = was.recall;
    expected.weights.text = 0.6;
    expected.rank_constant = 30;
    expected.overfetch = 6;
    expected.recency_half_life_secs = 60;
    expected.importance_span = 0.1;
    assert_eq!(now.recall, expected);
}
