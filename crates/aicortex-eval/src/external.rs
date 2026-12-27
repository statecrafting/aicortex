//! A public benchmark as a source of memories and questions (spec 040 B-9,
//! FR-006).
//!
//! `eval/external/<suite>/suite.toml` names the suite, its version, source and
//! licence, and the SHA-256 of each of its files. The data itself is the
//! operator's to supply. A file with another digest is refused before it is
//! read as anything.
//!
//! The one layout known is LongMemEval's: a JSON list of questions, each with
//! the chat sessions it is asked over and the ids of those that hold its
//! evidence. All questions are measured in one temporary instance, each in a
//! scope of its own that holds only its sessions. What is scored is which
//! sessions recall returns, and no model reads or judges an answer.
//!
//! The figures are for comparison with those published elsewhere. They are no
//! part of `check` and never become a baseline.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use aicortex_embed::{EmbeddingProvider, activate_provider};
use aicortex_gate::Gate;
use aicortex_recall::{FixedClock, Query, Recall, RecallConfig};
use aicortex_store::{Lifecycle, ScopeId};
use aicortex_types::claim_time::CivilDate;
use aicortex_types::{AicortexTime, MemoryId, MemoryKind, Scope};
use rahi_store::StoreHandle;
use rahi_types::{Error, Sub, UnixSeconds};
use ring::digest::{SHA256, digest};
use serde::Deserialize;
use toml::value::Datetime;

use crate::corpus::CorpusMemory;
use crate::metrics::{Grades, QueryScores, Summary};
use crate::report::{Metrics, quoted, summary_metrics, table};
use crate::runner::{self, Node, Profile, Shared, Stored};

const FORMAT: u32 = 1;
const DAY_SECS: u64 = 86_400;

/// The most text of one session a single memory holds. A longer session goes
/// into several, which stays below what the gate admits.
const MEMORY_BYTES: usize = 48 * 1024;

fn refuse(reason: impl Into<String>) -> Error {
    Error::Validation(reason.into())
}

/// How a suite's files are read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Layout {
    #[serde(rename = "longmemeval")]
    LongMemEval,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct SuiteFile {
    name: String,
    sha256: String,
}

/// What this repository holds of a benchmark (D-4).
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Suite {
    format: u32,
    /// Its name, which is also its directory's.
    pub name: String,
    layout: Layout,
    /// The version the digests are of.
    pub version: String,
    /// Where it is published.
    pub source: String,
    /// The identifier of its licence.
    pub licence: String,
    /// When that was read from the source.
    pub licence_read_on: Datetime,
    #[serde(rename = "file")]
    files: Vec<SuiteFile>,
}

impl Suite {
    /// Read `<root>/external/<name>/suite.toml`.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when it cannot be read, [`Error::Validation`] when it is
    /// not the documented shape or names another suite.
    pub fn load(root: &Path, name: &str) -> Result<Self, Error> {
        let path = root.join("external").join(name).join("suite.toml");
        let text = std::fs::read_to_string(&path)
            .map_err(|error| Error::Io(format!("cannot read {}: {error}", path.display())))?;
        let suite: Self = toml::from_str(&text)
            .map_err(|error| refuse(format!("{} does not read: {error}", path.display())))?;
        if suite.format != FORMAT || suite.name != name || suite.files.is_empty() {
            return Err(refuse(format!(
                "{} is not format {FORMAT}, names another suite, or pins no file",
                path.display()
            )));
        }
        Ok(suite)
    }

    /// Check the bytes of a data file against the pinned digests, and read
    /// them.
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] when no pinned file has this digest, or the file
    /// is not in the suite's layout.
    pub fn admit(&self, bytes: &[u8]) -> Result<Dataset, Error> {
        let mut found = String::new();
        for byte in digest(&SHA256, bytes).as_ref() {
            let _ = write!(found, "{byte:02x}");
        }
        let file = self
            .files
            .iter()
            .find(|file| file.sha256 == found)
            .ok_or_else(|| {
                refuse(format!(
                    "the file's SHA-256 is {found}, which {} {} does not pin",
                    self.name, self.version
                ))
            })?;
        let questions = match self.layout {
            Layout::LongMemEval => long_mem_eval(bytes)?,
        };
        Ok(Dataset {
            file: file.name.clone(),
            sha256: found,
            questions,
        })
    }
}

/// A data file that has a pinned digest.
#[derive(Clone, Debug)]
pub struct Dataset {
    file: String,
    sha256: String,
    questions: Vec<Question>,
}

#[derive(Clone, Debug)]
struct Question {
    id: String,
    kind: String,
    text: String,
    asked: AicortexTime,
    sessions: Vec<Session>,
    /// The ids of the sessions that hold the evidence.
    evidence: Vec<String>,
    /// Whether the sessions do not answer it, by the suite's design.
    abstention: bool,
}

#[derive(Clone, Debug)]
struct Session {
    id: String,
    at: AicortexTime,
    text: String,
}

/// An entry as LongMemEval writes it. What is not used here is not read: the
/// expected answer, and which turn holds the evidence.
#[derive(Deserialize)]
struct Entry {
    question_id: String,
    question_type: String,
    question: String,
    question_date: String,
    haystack_session_ids: Vec<String>,
    haystack_dates: Vec<String>,
    haystack_sessions: Vec<Vec<Turn>>,
    answer_session_ids: Vec<String>,
}

#[derive(Deserialize)]
struct Turn {
    role: String,
    content: String,
}

fn long_mem_eval(bytes: &[u8]) -> Result<Vec<Question>, Error> {
    let entries: Vec<Entry> = serde_json::from_slice(bytes)
        .map_err(|error| refuse(format!("the file is not in LongMemEval's layout: {error}")))?;
    let mut questions = Vec::with_capacity(entries.len());
    for entry in entries {
        let id = entry.question_id;
        let broken = |what: &str| refuse(format!("question {id}: {what}"));
        let sessions = entry.haystack_sessions.len();
        if entry.haystack_session_ids.len() != sessions || entry.haystack_dates.len() != sessions {
            return Err(broken(
                "its sessions, their ids and their dates differ in number",
            ));
        }
        let time = |text: &str| moment(text).ok_or_else(|| broken("a date does not read"));
        let sessions = entry
            .haystack_session_ids
            .into_iter()
            .zip(&entry.haystack_dates)
            .zip(entry.haystack_sessions)
            .map(|((id, date), turns)| {
                let mut text = String::new();
                for turn in turns {
                    let _ = writeln!(text, "{}: {}", turn.role, turn.content);
                }
                let at = time(date)?;
                Ok(Session { id, at, text })
            })
            .collect::<Result<_, Error>>()?;
        questions.push(Question {
            asked: time(&entry.question_date)?,
            abstention: id.ends_with("_abs"),
            kind: entry.question_type,
            text: entry.question,
            sessions,
            evidence: entry.answer_session_ids,
            id,
        });
    }
    Ok(questions)
}

/// `2023/05/20 (Sat) 02:21`, read as UTC. The weekday is not checked.
fn moment(text: &str) -> Option<AicortexTime> {
    let mut words = text.split_whitespace();
    let mut date = words.next()?.split('/');
    let (year, month, day) = (
        date.next()?.parse::<u16>().ok()?,
        date.next()?.parse::<u8>().ok()?,
        date.next()?.parse::<u8>().ok()?,
    );
    let mut clock = words.last()?.split(':');
    let hour = clock.next()?.parse::<u64>().ok().filter(|h| *h < 24)?;
    let minute = clock.next()?.parse::<u64>().ok().filter(|m| *m < 60)?;
    if date.next().is_some() || clock.next().is_some() || year < 1970 {
        return None;
    }
    CivilDate::ymd(year, month, day).ok()?;
    // Days since 1970-01-01, counted in years that start in March, so that a
    // leap day is the last of its year.
    let (month, day) = (u64::from(month), u64::from(day));
    let year = u64::from(year) - u64::from(month < 3);
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let days = 365 * year + year / 4 - year / 100 + year / 400 + day_of_year - 719_468;
    Some(AicortexTime::new(
        days * DAY_SECS + hour * 3600 + minute * 60,
    ))
}

/// `text` in pieces of at most `limit` bytes, cut after a line where there is
/// one. Joined, they are `text` again.
fn pieces(mut text: &str, limit: usize) -> Vec<&str> {
    let mut out = Vec::new();
    while text.len() > limit {
        let end = text.floor_char_boundary(limit);
        let (head, _) = text.split_at(end);
        let (piece, rest) = text.split_at(head.rfind('\n').map_or(end, |at| at + 1));
        out.push(piece);
        text = rest;
    }
    out.push(text);
    out
}

/// What became of the sessions of the questions that were asked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Imported {
    /// Sessions, counted once for every question they belong to.
    pub sessions: usize,
    /// Memories that were stored for them.
    pub memories: usize,
    /// Memories with the same content as one already in the scope.
    pub merged: usize,
    /// Memories the write gate did not admit. Their text cannot be found.
    pub not_admitted: usize,
}

/// One question's result. It holds no text of the suite.
#[derive(Clone, Debug, PartialEq)]
pub struct Answered {
    /// The suite's question type.
    pub kind: String,
    /// The B-3 metrics over sessions.
    pub scores: QueryScores,
    /// The ids of the sessions returned, best first.
    pub returned: Vec<String>,
}

/// What a suite came to.
#[derive(Clone, Debug, PartialEq)]
pub struct External {
    suite: Suite,
    file: String,
    sha256: String,
    profile: String,
    recall: RecallConfig,
    k: usize,
    model: String,
    dims: u16,
    /// Questions without an answer, which are not asked.
    pub skipped: usize,
    /// What was imported.
    pub imported: Imported,
    /// Each question asked, by id.
    pub questions: BTreeMap<String, Answered>,
}

/// Import every question's sessions and recall it.
///
/// The future needs a multi-thread tokio runtime, as the store does.
///
/// # Errors
///
/// Those of [`runner::run`], and [`Error::Validation`] for a file without a
/// question that has an answer.
pub async fn run<P: EmbeddingProvider>(
    suite: &Suite,
    dataset: &Dataset,
    profile: &Profile,
    provider: P,
) -> Result<External, Error> {
    let node = Node::open().await?;
    let outcome = measure(
        &node.store.handle(),
        suite,
        dataset,
        profile,
        Shared::new(provider),
    )
    .await;
    let stopped = node.store.shutdown().await;
    drop(node.dir);
    let measured = outcome?;
    stopped?;
    Ok(measured)
}

async fn measure<P: EmbeddingProvider>(
    store: &StoreHandle,
    suite: &Suite,
    dataset: &Dataset,
    profile: &Profile,
    provider: Shared<P>,
) -> Result<External, Error> {
    let asked: Vec<&Question> = dataset.questions.iter().filter(|q| !q.abstention).collect();
    // The workers' clock is later than all there is, and each question has one
    // of its own.
    let newest = asked
        .iter()
        .flat_map(|q| q.sessions.iter().map(|s| s.at).chain([q.asked]))
        .max()
        .ok_or_else(|| refuse("the file asks nothing that has an answer"))?;
    let clock = UnixSeconds::new(newest.get().saturating_add(DAY_SECS));
    let model = activate_provider(store, &provider, clock).await?.model;
    let mut measured = External {
        suite: suite.clone(),
        file: dataset.file.clone(),
        sha256: dataset.sha256.clone(),
        profile: profile.name.clone(),
        recall: profile.recall,
        k: profile.k,
        model: model.model_id.as_str().to_owned(),
        dims: model.dims,
        skipped: dataset.questions.len() - asked.len(),
        imported: Imported::default(),
        questions: BTreeMap::new(),
    };
    let mut next = 1;
    for (n, question) in asked.into_iter().enumerate() {
        let scope = Scope::personal(Sub::new(format!("aicortex-eval-{n}")));
        let held = import(store, &scope, question, &mut next, &mut measured.imported).await?;
        let scope_id = ScopeId::of(&scope);
        runner::drain_embeddings(store, &scope_id, provider.clone(), clock).await?;
        runner::extract(store, &scope_id, clock).await?;

        let newest = question.sessions.iter().map(|session| session.at).max();
        let now = newest.map_or(question.asked, |newest| newest.max(question.asked));
        let recall = Recall::new(
            store.clone(),
            provider.clone(),
            FixedClock(UnixSeconds::new(now.get())),
            profile.recall,
        );
        let mut request = Query::new(scope, question.text.clone(), profile.k);
        request.budget = profile.channel_budget;
        let result = runner::ask(&recall, &request, &question.id).await?;

        let mut returned: Vec<&str> = Vec::new();
        for memory in &result.memories {
            for session in held.get(&memory.memory_id).into_iter().flatten() {
                if !returned.contains(session) {
                    returned.push(session);
                }
            }
        }
        let answered = Answered {
            kind: question.kind.clone(),
            scores: scores(&returned, &question.evidence, result.truncated()),
            returned: returned.into_iter().map(str::to_owned).collect(),
        };
        if measured
            .questions
            .insert(question.id.clone(), answered)
            .is_some()
        {
            return Err(refuse(format!("question {} is there twice", question.id)));
        }
    }
    Ok(measured)
}

/// Store the sessions of `question`, and say which sessions each memory holds.
async fn import<'a>(
    store: &StoreHandle,
    scope: &Scope,
    question: &'a Question,
    next: &mut u64,
    imported: &mut Imported,
) -> Result<BTreeMap<MemoryId, Vec<&'a str>>, Error> {
    let (gate, lifecycle) = (Gate::standard(), Lifecycle::new());
    let mut held: BTreeMap<MemoryId, Vec<&str>> = BTreeMap::new();
    for session in &question.sessions {
        imported.sessions += 1;
        for text in pieces(&session.text, MEMORY_BYTES) {
            let memory = CorpusMemory {
                id: numbered(*next)?,
                kind: MemoryKind::Observation,
                created: session.at,
                title: None,
                text: text.to_owned(),
                supersedes: None,
                conversation: None,
            };
            *next += 1;
            let id = match runner::capture(store, &gate, &lifecycle, scope, &memory).await? {
                Stored::New => {
                    imported.memories += 1;
                    memory.id
                }
                Stored::Merged(id) => {
                    imported.merged += 1;
                    id
                }
                Stored::NotAdmitted(_) => {
                    imported.not_admitted += 1;
                    continue;
                }
            };
            held.entry(id).or_default().push(&session.id);
        }
    }
    Ok(held)
}

/// The `n`th id of a run, so that two runs give a memory the same one.
fn numbered(n: u64) -> Result<MemoryId, Error> {
    let (high, low) = (n >> 48, n & 0xffff_ffff_ffff);
    MemoryId::parse(&format!("019b0000-0000-7000-8{high:03x}-{low:012x}"))
        .map_err(|error| Error::Integrity(error.to_string()))
}

/// Score sessions as B-3 scores memories: each session stands as an id, and
/// the evidence sessions are relevant, all to the same degree.
fn scores(returned: &[&str], evidence: &[String], truncated: bool) -> QueryScores {
    let mut ids: BTreeMap<&str, MemoryId> = BTreeMap::new();
    let mut id_of = |session| {
        let n = ids.len() as u64;
        // `numbered` cannot fail for so small a number.
        *ids.entry(session)
            .or_insert_with(|| numbered(n).unwrap_or_else(|_| MemoryId::now_v7()))
    };
    let grades: Grades = evidence.iter().map(|session| (id_of(session), 1)).collect();
    let ranked: Vec<MemoryId> = returned.iter().map(|session| id_of(session)).collect();
    QueryScores::of(&ranked, &grades, truncated)
}

/// The means of some questions, and the share of them for which all of the
/// evidence, or any of it, is among the first `k` sessions.
fn metrics<'a>(answered: impl Iterator<Item = (&'a String, &'a Answered)>) -> Metrics {
    let scores: BTreeMap<String, QueryScores> = answered
        .map(|(id, answered)| (id.clone(), answered.scores))
        .collect();
    let mut metrics = summary_metrics(&Summary::of(&scores));
    let recall_at = |scores: &QueryScores, k: u8| match k {
        5 => scores.recall_at_5,
        10 => scores.recall_at_10,
        _ => scores.recall_at_20,
    };
    for k in [5, 10, 20] {
        let found: Vec<f64> = scores
            .values()
            .filter_map(|scores| recall_at(scores, k))
            .collect();
        if found.is_empty() {
            continue;
        }
        let share = |of: fn(f64) -> bool| {
            found.iter().filter(|recall| of(**recall)).count() as f64 / found.len() as f64
        };
        metrics.insert(format!("recall_all_at_{k}"), share(|recall| recall >= 1.0));
        metrics.insert(format!("recall_any_at_{k}"), share(|recall| recall > 0.0));
    }
    metrics
}

impl External {
    /// The means over all questions asked.
    #[must_use]
    pub fn metrics(&self) -> Metrics {
        metrics(self.questions.iter())
    }

    /// The report. Two runs of one build write the same.
    #[must_use]
    pub fn to_toml(&self, commit: &str) -> String {
        let mut out = format!("format = {FORMAT}\n");
        for (name, text) in [
            ("suite", &self.suite.name),
            ("version", &self.suite.version),
            ("source", &self.suite.source),
            ("file", &self.file),
            ("sha256", &self.sha256),
            ("commit", &commit.to_owned()),
            ("profile", &self.profile),
            ("model", &self.model),
        ] {
            let _ = writeln!(out, "{name} = {}", quoted(text));
        }
        let _ = writeln!(
            out,
            "dims = {}\nk = {}\nasked = {}\nskipped_without_an_answer = {}\n",
            self.dims,
            self.k,
            self.questions.len(),
            self.skipped
        );
        let (recall, weights) = (self.recall, self.recall.weights);
        let _ = writeln!(
            out,
            "[configuration]\nrank_constant = {}\noverfetch = {}\nrecency_half_life_secs = {}\n\
             importance_span = {:?}\nfreshness_limit = {}\n\
             weights = {{ vector = {:?}, text = {:?}, recency = {:?}, graph = {:?} }}\n",
            recall.rank_constant,
            recall.overfetch,
            recall.recency_half_life_secs,
            recall.importance_span,
            recall.freshness_limit,
            weights.vector,
            weights.text,
            weights.recency,
            weights.graph,
        );
        let imported = self.imported;
        let _ = writeln!(
            out,
            "[imported]\nsessions = {}\nmemories = {}\nmerged = {}\nnot_admitted = {}",
            imported.sessions, imported.memories, imported.merged, imported.not_admitted
        );
        table(&mut out, "metrics", &self.metrics());
        let mut kinds: BTreeMap<&str, usize> = BTreeMap::new();
        for answered in self.questions.values() {
            *kinds.entry(&answered.kind).or_default() += 1;
        }
        for (kind, count) in kinds {
            let of_kind = self.questions.iter().filter(|(_, a)| a.kind == kind);
            let _ = writeln!(out, "\n[types.{}]\nasked = {count}", quoted(kind));
            for (name, value) in metrics(of_kind) {
                let _ = writeln!(out, "{name} = {value:?}");
            }
        }
        for (id, answered) in &self.questions {
            let returned: Vec<String> = answered.returned.iter().map(|id| quoted(id)).collect();
            let _ = writeln!(
                out,
                "\n[questions.{}]\ntype = {}\nreturned = [{}]",
                quoted(id),
                quoted(&answered.kind),
                returned.join(", ")
            );
        }
        out
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_date_of_the_suite_is_read_as_utc() {
        for (text, seconds) in [
            ("1970/01/01 (Thu) 00:00", 0),
            ("2000/02/29 (Tue) 12:30", 951_827_400),
            ("2023/05/20 (Sat) 02:21", 1_684_549_260),
            ("2024/03/01 (Fri) 00:00", 1_709_251_200),
        ] {
            assert_eq!(moment(text).map(AicortexTime::get), Some(seconds), "{text}");
        }
        for text in [
            "",
            "2023/05/20",
            "2023/02/29 (Wed) 02:21",
            "2023/05/20 (Sat) 24:00",
            "2023/05/20 (Sat) 02:60",
            "2023-05-20 02:21",
            "1969/12/31 (Wed) 00:00",
        ] {
            assert_eq!(moment(text), None, "{text}");
        }
    }

    #[test]
    fn a_long_session_is_cut_after_a_line_and_loses_nothing() {
        assert_eq!(pieces("one\ntwo\n", 8), ["one\ntwo\n"]);
        assert_eq!(pieces("one\ntwo\nsix\n", 9), ["one\ntwo\n", "six\n"]);
        // A line longer than the limit is cut between two characters.
        assert_eq!(pieces("ééé", 3), ["é", "é", "é"]);
        assert_eq!(pieces("", 3), [""]);
    }

    #[test]
    fn sessions_are_scored_by_their_place() {
        let evidence = ["a".to_owned(), "b".to_owned()];
        let found = scores(&["x", "a", "y", "z", "w", "b"], &evidence, false);
        assert_eq!(found.recall_at_5, Some(0.5));
        assert_eq!(found.recall_at_10, Some(1.0));
        assert_eq!(found.reciprocal_rank, Some(0.5));
    }
}
