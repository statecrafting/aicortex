//! Preregistered confirmation on a sealed set (spec 040 B-10, FR-007).
//!
//! A preregistration is a file of `eval/prereg/`. It says what a run is to
//! show before the run is made. The set it names is held outside the
//! repository, and only its digest is here. What decides whether a run may be
//! made is the first-parent history of the default branch, read through `git`:
//! never the working copy, and never the time a commit claims.
//!
//! ```toml
//! format = 1
//! hypothesis = "A lower text weight finds more paraphrases."
//! metric = "recall_at_10"
//! sample_size = 40          # queries of the set that have this metric
//! headroom = 0.15           # expected distance from the baseline to 1
//!
//! [set]
//! name = "team-2027-01"
//! digest = "sha256:<64 hexadecimal digits>"
//!
//! [rule]                    # on candidate minus baseline
//! pass_at = 0.03            # this much or more passes
//! fail_at = 0.0             # this much or less fails
//!
//! [baseline]
//! profile = "default"
//!
//! [candidate]
//! profile = "default"
//! weights = { text = 0.6 }
//! ```
//!
//! A run appends `[outcome]`, and the commit that brings it to the default
//! branch is the run's record.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;

use aicortex_recall::Weights;
use rahi_types::Error;
use ring::digest::{Context, SHA256};
use serde::Deserialize;

use crate::corpus::{Category, Corpus, JUDGMENTS, MEMORIES, QUERIES};
use crate::report::{Quality, quoted, summary_metrics};
use crate::runner::Profile;

/// The branch whose history decides, unless another is named.
pub const DEFAULT_BRANCH: &str = "origin/main";

/// Where the preregistrations are, below the evaluation's root.
const DIRECTORY: &str = "prereg";

const FORMAT: u32 = 1;

/// The metrics a confirmation can rest on: a higher value is better, and 1 is
/// the most each can be.
const METRICS: [&str; 7] = [
    "recall_at_5",
    "recall_at_10",
    "recall_at_20",
    "precision_at_5",
    "mrr",
    "ndcg_at_10",
    "no_answer_rate",
];

/// How far apart two values may be and still count as equal, so that a rule
/// written as 0.03 is met by a difference of 0.03.
const ROUNDING: f64 = 1e-9;

fn refuse(reason: impl Into<String>) -> Error {
    Error::Validation(reason.into())
}

/// The sealed set a preregistration is for.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetRef {
    /// Its name, for people.
    pub name: String,
    /// What it is recognized by, as [`SealedSet::digest`] writes it.
    pub digest: String,
}

/// What maps a result to an outcome.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    /// A difference of this much or more passes.
    pub pass_at: f64,
    /// A difference of this much or less fails.
    pub fail_at: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct WeightChanges {
    vector: Option<f64>,
    text: Option<f64>,
    recency: Option<f64>,
    graph: Option<f64>,
}

/// One of the two configurations compared: a profile, and what differs.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Configuration {
    profile: String,
    #[serde(default)]
    weights: WeightChanges,
    rank_constant: Option<u32>,
    overfetch: Option<usize>,
    recency_half_life_secs: Option<u64>,
    importance_span: Option<f64>,
}

impl Configuration {
    /// The profile to run, called `name` in reports.
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] for a profile that does not exist.
    pub fn profile(&self, name: &str) -> Result<Profile, Error> {
        let mut profile = Profile::named(&self.profile)
            .ok_or_else(|| refuse(format!("no profile named {}", self.profile)))?;
        name.clone_into(&mut profile.name);
        let recall = &mut profile.recall;
        let shipped = recall.weights;
        recall.weights = Weights {
            vector: self.weights.vector.unwrap_or(shipped.vector),
            text: self.weights.text.unwrap_or(shipped.text),
            recency: self.weights.recency.unwrap_or(shipped.recency),
            graph: self.weights.graph.unwrap_or(shipped.graph),
        };
        recall.rank_constant = self.rank_constant.unwrap_or(recall.rank_constant);
        recall.overfetch = self.overfetch.unwrap_or(recall.overfetch);
        recall.recency_half_life_secs = self
            .recency_half_life_secs
            .unwrap_or(recall.recency_half_life_secs);
        recall.importance_span = self.importance_span.unwrap_or(recall.importance_span);
        Ok(profile)
    }
}

/// What is said before a run.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Terms {
    format: u32,
    hypothesis: String,
    metric: String,
    sample_size: usize,
    headroom: f64,
    set: SetRef,
    rule: Rule,
    baseline: Configuration,
    candidate: Configuration,
    /// The record of a run. Any shape counts as one.
    outcome: Option<toml::Value>,
}

/// A preregistration that was read and checked.
#[derive(Clone, Debug, PartialEq)]
pub struct Preregistration(Terms);

impl Preregistration {
    /// Read the text of a preregistration that has no outcome.
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] naming what is missing, malformed or cannot be
    /// decided on.
    pub fn parse(text: &str) -> Result<Self, Error> {
        let terms: Terms = toml::from_str(text)
            .map_err(|error| refuse(format!("the preregistration does not read: {error}")))?;
        let unit = |value: f64| value.is_finite() && (0.0..=1.0).contains(&value);
        let digest = terms.set.digest.strip_prefix("sha256:").unwrap_or_default();
        let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
        let problem = if terms.format != FORMAT {
            "its format is not supported"
        } else if terms.outcome.is_some() {
            "it holds an outcome, so its set has been run for it"
        } else if terms.hypothesis.trim().is_empty() {
            "it states no hypothesis"
        } else if !METRICS.contains(&terms.metric.as_str()) {
            "its metric is not one a confirmation can rest on"
        } else if terms.sample_size == 0 {
            "its sample size is zero"
        } else if digest.len() != 64 || !digest.bytes().all(hex) {
            "its digest is not sha256: and 64 lowercase hexadecimal digits"
        } else if !unit(terms.headroom) || !unit(terms.rule.pass_at) {
            "its headroom and pass_at are between 0 and 1"
        } else if !(terms.rule.fail_at.is_finite() && terms.rule.fail_at < terms.rule.pass_at) {
            "its rule has no room between fail_at and pass_at"
        } else if terms.headroom < terms.rule.pass_at {
            "its expected headroom is smaller than the gain it asks for, \
             so its set cannot confirm anything"
        } else if terms.baseline.profile("same")? == terms.candidate.profile("same")? {
            "its two configurations are the same"
        } else {
            return Ok(Self(terms));
        };
        Err(refuse(format!("the preregistration is refused: {problem}")))
    }

    /// The configuration a gain is measured from.
    #[must_use]
    pub const fn baseline(&self) -> &Configuration {
        &self.0.baseline
    }

    /// The configuration that is to show a gain.
    #[must_use]
    pub const fn candidate(&self) -> &Configuration {
        &self.0.candidate
    }

    /// Hold `set` to what was said of it.
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] for another digest, another sample size, or a
    /// judgment the owner has not reviewed (D-11).
    pub fn admits(&self, set: &SealedSet) -> Result<(), Error> {
        if set.digest != self.0.set.digest {
            return Err(refuse(format!(
                "the set's digest is {}, and the preregistration is for {}",
                set.digest, self.0.set.digest
            )));
        }
        let unreviewed = set.corpus.unreviewed().len();
        if unreviewed > 0 {
            return Err(refuse(format!(
                "the owner has not reviewed {unreviewed} of the set's judgments"
            )));
        }
        let unanswered = self.0.metric == "no_answer_rate";
        let queries = set.corpus.queries().values();
        let sample = queries
            .filter(|query| (query.category == Category::NoAnswer) == unanswered)
            .count();
        if sample != self.0.sample_size {
            return Err(refuse(format!(
                "the set has {sample} queries with a value for {}, and {} were registered",
                self.0.metric, self.0.sample_size
            )));
        }
        Ok(())
    }

    /// What the two results mean under the registered rule.
    ///
    /// # Errors
    ///
    /// [`Error::Integrity`] when the metric has no value.
    pub fn judge(&self, baseline: &Quality, candidate: &Quality) -> Result<Outcome, Error> {
        let value = |quality: &Quality| {
            summary_metrics(&quality.summary)
                .get(&self.0.metric)
                .copied()
                .ok_or_else(|| Error::Integrity(format!("{} has no value", self.0.metric)))
        };
        let (was, now) = (value(baseline)?, value(candidate)?);
        let (gain, rule) = (now - was, self.0.rule);
        let verdict = if gain >= rule.pass_at - ROUNDING {
            Verdict::Pass
        } else if 1.0 - was < rule.pass_at - ROUNDING {
            // No candidate could have passed, so this one did not fail.
            Verdict::Inconclusive
        } else if gain <= rule.fail_at + ROUNDING {
            Verdict::Fail
        } else {
            Verdict::Inconclusive
        };
        Ok(Outcome {
            verdict,
            metric: self.0.metric.clone(),
            baseline: was,
            candidate: now,
            model: candidate.model.clone(),
        })
    }
}

/// What a confirmation came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The gain was as large as registered.
    Pass,
    /// It was not.
    Fail,
    /// The result says neither.
    Inconclusive,
}

impl Verdict {
    /// The word the record uses.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::Inconclusive => "inconclusive",
        }
    }
}

/// The result of one run. It holds two means, and nothing of a single query.
#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    /// What the rule says.
    pub verdict: Verdict,
    /// The registered metric.
    pub metric: String,
    /// Its value under the baseline.
    pub baseline: f64,
    /// Its value under the candidate.
    pub candidate: f64,
    /// The embedding model of both.
    pub model: String,
}

impl Outcome {
    /// The table a run appends to its preregistration.
    #[must_use]
    pub fn to_toml(&self, date: &str, standing: &Standing) -> String {
        let mut out = String::from("\n[outcome]\n");
        for (name, text) in [
            ("verdict", self.verdict.label()),
            ("date", date),
            ("commit", &standing.head),
            ("branch_commit", &standing.tip),
            ("metric", &self.metric),
            ("model", &self.model),
        ] {
            let _ = writeln!(out, "{name} = {}", quoted(text));
        }
        for (name, value) in [("baseline", self.baseline), ("candidate", self.candidate)] {
            let _ = writeln!(out, "{name} = {value:?}");
        }
        out
    }
}

/// A set that is held outside the repository, in the corpus's file layout.
#[derive(Clone, Debug)]
pub struct SealedSet {
    /// SHA-256 over the three files, each with its name and its length.
    pub digest: String,
    /// What they hold.
    pub corpus: Corpus,
}

impl SealedSet {
    /// Read the set in `directory`. The digest is of the bytes that were read.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] for a file that cannot be read, [`Error::Validation`]
    /// for files that are not a corpus. Neither repeats what the files hold
    /// beyond what [`Corpus::parse`] says.
    pub fn load(directory: &Path) -> Result<Self, Error> {
        let mut context = Context::new(&SHA256);
        let mut texts = Vec::new();
        for name in [MEMORIES, QUERIES, JUDGMENTS] {
            let path = directory.join(name);
            let text = std::fs::read_to_string(&path)
                .map_err(|error| Error::Io(format!("cannot read {}: {error}", path.display())))?;
            for part in [name, &text] {
                context.update(&(part.len() as u64).to_le_bytes());
                context.update(part.as_bytes());
            }
            texts.push(text);
        }
        let mut digest = String::from("sha256:");
        for byte in context.finish().as_ref() {
            let _ = write!(digest, "{byte:02x}");
        }
        let [memories, queries, judgments] = texts.as_slice() else {
            return Err(Error::Integrity("a set has three files".to_owned()));
        };
        let corpus = Corpus::parse(memories, queries, judgments)
            .map_err(|error| refuse(error.to_string()))?;
        Ok(Self { digest, corpus })
    }
}

/// Where the history stood when a run was allowed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Standing {
    /// The branch's newest commit.
    pub tip: String,
    /// The commit that is checked out.
    pub head: String,
}

fn git(root: &Path, arguments: &[&str]) -> Result<String, Error> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(arguments)
        // A hook sets these, and they would win over the directory.
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()
        .map_err(|error| Error::Io(format!("git does not run: {error}")))?;
    if !output.status.success() {
        return Err(Error::Io(format!(
            "git {} failed: {}",
            arguments.first().unwrap_or(&""),
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    String::from_utf8(output.stdout)
        .map_err(|_| Error::Integrity("git answered with text that is not UTF-8".to_owned()))
}

/// The commit that is checked out, with `-dirty` when a tracked file differs
/// from it.
///
/// # Errors
///
/// [`Error::Io`] when `git` cannot answer.
pub fn checked_out(root: &Path) -> Result<String, Error> {
    let asked = [
        "describe",
        "--always",
        "--dirty",
        "--abbrev=40",
        "--exclude=*",
    ];
    git(root, &asked).map(|commit| commit.trim().to_owned())
}

/// The preregistrations at `commit`, as text by file name.
fn files_at(root: &Path, commit: &str) -> Result<BTreeMap<String, String>, Error> {
    let directory = format!("./{DIRECTORY}/");
    let listed = git(root, &["ls-tree", "-z", "--name-only", commit, &directory])?;
    let mut files = BTreeMap::new();
    for path in listed.split('\0').filter(|path| path.ends_with(".toml")) {
        let name = path.rsplit('/').next().unwrap_or(path);
        let text = git(root, &["show", &format!("{commit}:{directory}{name}")])?;
        files.insert(name.to_owned(), text);
    }
    Ok(files)
}

/// The digest of the set that `text` records a run of.
fn run_of(text: &str) -> Option<String> {
    let table: toml::Table = toml::from_str(text).ok()?;
    table.get("outcome")?;
    let digest = table.get("set")?.get("digest")?.as_str()?;
    Some(digest.to_owned())
}

/// Read the preregistration `name` from the history of `branch`, and refuse it
/// unless a run may be made for it now (FR-007).
///
/// The history is the one this clone has; nothing is fetched.
///
/// # Errors
///
/// [`Error::Validation`] when the preregistration is not on the branch, has
/// been run, was committed or last changed after the first run of its set, or
/// differs in the working copy; [`Error::Io`] when `git` cannot answer.
pub fn registered(
    root: &Path,
    branch: &str,
    name: &str,
) -> Result<(Preregistration, Standing), Error> {
    let commit_of = |name: &str| {
        let spec = format!("{name}^{{commit}}");
        git(root, &["rev-parse", "--verify", "--end-of-options", &spec])
            .map(|id| id.trim().to_owned())
    };
    if git(root, &["rev-parse", "--is-shallow-repository"])?.trim() != "false" {
        return Err(refuse(
            "this clone is shallow, so an earlier run could be out of sight; fetch the whole history",
        ));
    }
    let standing = Standing {
        tip: commit_of(branch)?,
        head: commit_of("HEAD")?,
    };
    let file = format!("{name}.toml");
    // Every commit that changed a preregistration, the oldest first. With
    // `--first-parent`, a merge counts as what it brought to the branch.
    let changes = git(
        root,
        &[
            "log",
            "--first-parent",
            "--full-history",
            "--reverse",
            "--format=%H",
            &standing.tip,
            "--",
            &format!("./{DIRECTORY}"),
        ],
    )?;
    let mut first_run: BTreeMap<String, usize> = BTreeMap::new();
    let mut since: Option<(usize, String)> = None;
    for (at, commit) in changes.split_whitespace().enumerate() {
        let files = files_at(root, commit)?;
        for text in files.values() {
            if let Some(digest) = run_of(text) {
                first_run.entry(digest).or_insert(at);
            }
        }
        match files.get(&file) {
            Some(text) if run_of(text).is_some() => {
                return Err(refuse(format!(
                    "the set has already been run for {name}: commit {commit} records it"
                )));
            }
            Some(text) if since.as_ref().is_some_and(|(_, held)| held == text) => {}
            Some(text) => since = Some((at, text.clone())),
            None => since = None,
        }
    }
    let Some((at, text)) = since else {
        return Err(refuse(format!(
            "{file} is not committed on {branch}; a preregistration comes before the run"
        )));
    };
    let preregistration = Preregistration::parse(&text)?;
    if first_run
        .get(&preregistration.0.set.digest)
        .is_some_and(|run| *run <= at)
    {
        return Err(refuse(format!(
            "{file} was committed, or last changed, after the first run of its set; \
             the set is development data now"
        )));
    }
    let working = root.join(DIRECTORY).join(&file);
    if std::fs::read_to_string(&working).ok().as_deref() != Some(text.as_str()) {
        return Err(refuse(format!(
            "{} differs from {branch}, or already holds an outcome that is not committed",
            working.display()
        )));
    }
    Ok((preregistration, standing))
}

/// Append `outcome` to the working copy of the preregistration `name`.
///
/// # Errors
///
/// [`Error::Io`] when the file cannot be written.
pub fn append(root: &Path, name: &str, outcome: &str) -> Result<(), Error> {
    use std::io::Write as _;
    let path = root.join(DIRECTORY).join(format!("{name}.toml"));
    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .and_then(|mut file| {
            file.write_all(outcome.as_bytes())?;
            file.sync_all()
        })
        .map_err(|error| Error::Io(format!("cannot write {}: {error}", path.display())))
}
