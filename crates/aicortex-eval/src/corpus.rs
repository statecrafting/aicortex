//! The judged corpus: its file format, and the checks it must pass before
//! anything is measured with it (spec 040 B-1, B-8, D-11).
//!
//! A corpus is a directory of three TOML files. Each starts with
//! `format = 1`, and an unknown key anywhere is an error, so a misspelled
//! `owner_reviewed_on` cannot pass for an unreviewed judgment.
//!
//! `memories.toml`, what is imported:
//!
//! ```toml
//! format = 1
//!
//! [[memory]]
//! id = "019b0000-0000-7000-8000-000000000002" # fixed, a UUIDv7
//! kind = "correction"                         # a memory kind of spec 011
//! created = 1767225600                        # Unix seconds
//! title = "Office"                            # optional
//! text = "The office moved to Lisbon."
//! supersedes = "019b0000-0000-7000-8000-000000000001" # optional
//! conversation = { id = "standup", turn = 2 } # optional: the turn it is
//! ```
//!
//! `queries.toml`, what is asked:
//!
//! ```toml
//! format = 1
//!
//! [[query]]
//! id = "office-city"      # lowercase letters, digits and hyphens
//! category = "superseded" # see `Category`
//! origin = "authored"     # or "failure": added because it failed (B-8)
//! text = "Which city is the office in?"
//! ```
//!
//! `judgments.toml`, exactly one per query, no-answer queries included:
//!
//! ```toml
//! format = 1
//!
//! [[judgment]]
//! query = "office-city"
//! judged_by = { kind = "agent", name = "drafting agent" } # or "owner"
//! judged_on = 2026-12-22
//! owner_reviewed_on = 2026-12-23 # absent until the owner has reviewed it
//! note = "The correction names the current city."
//! grades = [{ memory = "019b0000-0000-7000-8000-000000000002", grade = 3 }]
//! ```
//!
//! Grades are 3 (answers the query), 2 (answers part of it), 1 (related and
//! useful) and 0 (looks relevant and is not). A memory that is not listed is
//! grade 0; listing one at 0 records that somebody looked. A no-answer query
//! lists no grade above 0.

use core::fmt;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use aicortex_types::claim_time::CivilDate;
use aicortex_types::{AicortexTime, ConversationRef, MemoryId, MemoryKind};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use toml::value::Datetime;

use crate::metrics::Grades;

/// The format version this crate reads.
pub const FORMAT: u32 = 1;

/// The highest grade a judgment may give.
pub const MAX_GRADE: u8 = 3;

pub(crate) const MEMORIES: &str = "memories.toml";
pub(crate) const QUERIES: &str = "queries.toml";
pub(crate) const JUDGMENTS: &str = "judgments.toml";

/// Why a corpus was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CorpusError {
    /// A file could not be read.
    Read {
        /// The file.
        path: PathBuf,
        /// What the system said.
        reason: String,
    },
    /// A file is not the documented shape.
    Shape {
        /// Which of the three files.
        file: &'static str,
        /// What the parser said, with the line.
        reason: String,
    },
    /// The files parse and contradict the rules or each other. Every problem
    /// is listed, in file order, so one run is enough to fix them all.
    Invalid(Vec<String>),
}

impl fmt::Display for CorpusError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read { path, reason } => write!(f, "{}: {reason}", path.display()),
            Self::Shape { file, reason } => write!(f, "{file}: {reason}"),
            Self::Invalid(problems) => f.write_str(&problems.join("\n")),
        }
    }
}

impl core::error::Error for CorpusError {}

/// What a query tests: the minimum coverage of B-1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    /// The query repeats the memory's own words.
    ExactLookup,
    /// The query says the same thing in other words.
    Paraphrase,
    /// The answer is reached through an entity.
    MultiHop,
    /// Several similar memories exist and the newest is the answer.
    TemporalPreference,
    /// The query or the answer is negated.
    Negation,
    /// The first answer was superseded; the correction is the answer.
    Superseded,
    /// Nothing in the corpus answers the query.
    NoAnswer,
}

impl Category {
    /// Every category, in B-1's order.
    pub const ALL: [Self; 7] = [
        Self::ExactLookup,
        Self::Paraphrase,
        Self::MultiHop,
        Self::TemporalPreference,
        Self::Negation,
        Self::Superseded,
        Self::NoAnswer,
    ];
}

/// Why a query is in the corpus (B-8).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// Written to cover a category.
    Authored,
    /// Added because recall failed on it.
    Failure,
}

/// Who made a judgment.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Judge {
    /// The owner, or an agent drafting for the owner.
    pub kind: JudgeKind,
    /// The name within that kind.
    pub name: String,
}

/// The two kinds of judge of D-11.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JudgeKind {
    /// An agent drafted it.
    Agent,
    /// The owner made it.
    Owner,
}

/// One memory of the corpus.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CorpusMemory {
    /// Its fixed id, so two imports hold the same ids.
    pub id: MemoryId,
    /// Its kind.
    pub kind: MemoryKind,
    /// When it was captured, on the runner's injected clock.
    pub created: AicortexTime,
    /// Its title, when it has one.
    #[serde(default)]
    pub title: Option<String>,
    /// Its body.
    pub text: String,
    /// The older memory it replaces, when it does.
    #[serde(default)]
    pub supersedes: Option<MemoryId>,
    /// The conversation turn it is, when it is one (025 B-2).
    #[serde(default)]
    pub conversation: Option<ConversationRef>,
}

/// What somebody decided the right answer to one query is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Judgment {
    /// Who decided.
    pub judged_by: Judge,
    /// On which day.
    pub judged_on: CivilDate,
    /// On which day the owner reviewed an agent's draft.
    pub owner_reviewed_on: Option<CivilDate>,
    /// Why these memories have these grades.
    pub note: String,
    /// The grades, 0 to [`MAX_GRADE`].
    pub grades: Grades,
}

impl Judgment {
    /// Whether a baseline may rest on it (D-11): the owner made it or
    /// reviewed it.
    #[must_use]
    pub fn owner_reviewed(&self) -> bool {
        self.judged_by.kind == JudgeKind::Owner || self.owner_reviewed_on.is_some()
    }
}

/// One query with its judgment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CorpusQuery {
    /// What it tests.
    pub category: Category,
    /// Why it is here.
    pub origin: Origin,
    /// What is asked.
    pub text: String,
    /// The right answer.
    pub judgment: Judgment,
}

/// A corpus that passed every check. Both maps iterate in id order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Corpus {
    memories: BTreeMap<MemoryId, CorpusMemory>,
    queries: BTreeMap<String, CorpusQuery>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoriesFile {
    format: u32,
    memory: Vec<CorpusMemory>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueriesFile {
    format: u32,
    query: Vec<QueryEntry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueryEntry {
    id: String,
    category: Category,
    origin: Origin,
    text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JudgmentsFile {
    format: u32,
    judgment: Vec<JudgmentEntry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JudgmentEntry {
    query: String,
    judged_by: Judge,
    judged_on: Datetime,
    #[serde(default)]
    owner_reviewed_on: Option<Datetime>,
    note: String,
    grades: Vec<GradeEntry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GradeEntry {
    memory: MemoryId,
    grade: u8,
}

impl Corpus {
    /// Read and check the corpus in `directory`.
    ///
    /// # Errors
    ///
    /// [`CorpusError`]: a file that cannot be read, a file that is not the
    /// documented shape, or the list of every rule broken.
    pub fn load(directory: &Path) -> Result<Self, CorpusError> {
        let read = |file: &str| {
            let path = directory.join(file);
            std::fs::read_to_string(&path).map_err(|error| CorpusError::Read {
                path,
                reason: error.to_string(),
            })
        };
        Self::parse(&read(MEMORIES)?, &read(QUERIES)?, &read(JUDGMENTS)?)
    }

    /// Check the text of the three files.
    ///
    /// # Errors
    ///
    /// As [`Corpus::load`], without the reads.
    pub fn parse(memories: &str, queries: &str, judgments: &str) -> Result<Self, CorpusError> {
        let memories: MemoriesFile = shape(MEMORIES, memories)?;
        let queries: QueriesFile = shape(QUERIES, queries)?;
        let judgments: JudgmentsFile = shape(JUDGMENTS, judgments)?;

        let mut problems = Problems::default();
        problems.format(MEMORIES, memories.format);
        problems.format(QUERIES, queries.format);
        problems.format(JUDGMENTS, judgments.format);

        let memories = check_memories(memories.memory, &mut problems);
        let queries = check_queries(queries.query, &mut problems);
        let queries = check_judgments(queries, judgments.judgment, &memories, &mut problems);
        if problems.0.is_empty() {
            Ok(Self { memories, queries })
        } else {
            Err(CorpusError::Invalid(problems.0))
        }
    }

    /// The memories, by id.
    #[must_use]
    pub const fn memories(&self) -> &BTreeMap<MemoryId, CorpusMemory> {
        &self.memories
    }

    /// The queries with their judgments, by query id.
    #[must_use]
    pub const fn queries(&self) -> &BTreeMap<String, CorpusQuery> {
        &self.queries
    }

    /// The categories of B-1 no query covers. A fixture may leave some out;
    /// the golden corpus may not.
    #[must_use]
    pub fn uncovered(&self) -> Vec<Category> {
        let covered: BTreeSet<Category> = self.queries.values().map(|q| q.category).collect();
        Category::ALL
            .into_iter()
            .filter(|category| !covered.contains(category))
            .collect()
    }

    /// The ids of the queries whose judgment the owner has neither made nor
    /// reviewed. A baseline may not rest on them (B-8, D-11).
    #[must_use]
    pub fn unreviewed(&self) -> Vec<&str> {
        self.queries
            .iter()
            .filter(|(_, query)| !query.judgment.owner_reviewed())
            .map(|(id, _)| id.as_str())
            .collect()
    }
}

/// Everything wrong with a corpus, in the order it was found.
#[derive(Default)]
struct Problems(Vec<String>);

impl Problems {
    fn add(&mut self, file: &str, entry: impl fmt::Display, reason: impl fmt::Display) {
        self.0.push(format!("{file}: {entry}: {reason}"));
    }

    fn format(&mut self, file: &str, format: u32) {
        if format != FORMAT {
            self.add(
                file,
                "format",
                format!("{format} is not supported, this reads {FORMAT}"),
            );
        }
    }

    fn not_blank(&mut self, file: &str, entry: impl fmt::Display, field: &str, text: &str) {
        if text.trim().is_empty() {
            self.add(file, entry, format!("{field} is empty"));
        }
    }
}

fn shape<T: DeserializeOwned>(file: &'static str, text: &str) -> Result<T, CorpusError> {
    toml::from_str(text).map_err(|error| CorpusError::Shape {
        file,
        reason: error.to_string(),
    })
}

fn check_memories(
    entries: Vec<CorpusMemory>,
    problems: &mut Problems,
) -> BTreeMap<MemoryId, CorpusMemory> {
    let mut memories = BTreeMap::new();
    let mut bodies: BTreeMap<String, MemoryId> = BTreeMap::new();
    let mut turns: BTreeMap<ConversationRef, MemoryId> = BTreeMap::new();
    for memory in entries {
        let id = memory.id;
        if id.as_uuid().get_version_num() != 7 {
            problems.add(MEMORIES, id, "the id is not a UUIDv7 (011 B-1)");
        }
        problems.not_blank(MEMORIES, id, "text", &memory.text);
        // Capture merges equal content into the row already there (014 B-2),
        // so the second id would never exist and never be returned.
        let body = memory.text.split_whitespace().collect::<Vec<_>>().join(" ");
        if let Some(first) = bodies.insert(body, id) {
            problems.add(MEMORIES, id, format!("has the same text as {first}"));
        }
        if let Some(turn) = memory.conversation.clone()
            && let Some(first) = turns.insert(turn, id)
        {
            problems.add(MEMORIES, id, format!("is the same turn as {first}"));
        }
        if memories.insert(id, memory).is_some() {
            problems.add(MEMORIES, id, "the id is used twice");
        }
    }
    let mut replaced: BTreeMap<MemoryId, MemoryId> = BTreeMap::new();
    for (id, memory) in &memories {
        let Some(old) = memory.supersedes else {
            continue;
        };
        // Strictly newer, so a chain of supersessions cannot close.
        match memories.get(&old) {
            None => problems.add(MEMORIES, id, format!("supersedes {old}, which is absent")),
            Some(older) if older.created >= memory.created => problems.add(
                MEMORIES,
                id,
                format!("supersedes {old}, which is not older"),
            ),
            Some(_) => {}
        }
        if let Some(first) = replaced.insert(old, *id) {
            problems.add(
                MEMORIES,
                id,
                format!("supersedes {old}, which {first} already does"),
            );
        }
    }
    memories
}

fn check_queries(
    entries: Vec<QueryEntry>,
    problems: &mut Problems,
) -> BTreeMap<String, QueryEntry> {
    let mut queries = BTreeMap::new();
    for query in entries {
        let id = query.id.clone();
        let plain = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-';
        if id.is_empty() || !id.bytes().all(plain) {
            problems.add(
                QUERIES,
                format!("{id:?}"),
                "an id is lowercase letters, digits and hyphens",
            );
        }
        problems.not_blank(QUERIES, &id, "text", &query.text);
        if queries.insert(id.clone(), query).is_some() {
            problems.add(QUERIES, id, "the id is used twice");
        }
    }
    queries
}

fn check_judgments(
    mut queries: BTreeMap<String, QueryEntry>,
    entries: Vec<JudgmentEntry>,
    memories: &BTreeMap<MemoryId, CorpusMemory>,
    problems: &mut Problems,
) -> BTreeMap<String, CorpusQuery> {
    let superseded: BTreeSet<MemoryId> = memories.values().filter_map(|m| m.supersedes).collect();
    let mut judged = BTreeMap::new();
    for entry in entries {
        let id = entry.query.clone();
        let Some(query) = queries.remove(&id) else {
            let reason = if judged.contains_key(&id) {
                "the query is judged twice"
            } else {
                "no such query"
            };
            problems.add(JUDGMENTS, id, reason);
            continue;
        };
        let grades = check_grades(&id, entry.grades, memories, &superseded, problems);
        check_category(&id, query.category, &grades, memories, problems);
        problems.not_blank(JUDGMENTS, &id, "note", &entry.note);
        problems.not_blank(JUDGMENTS, &id, "judged_by.name", &entry.judged_by.name);
        let Some(judged_on) = day(&id, "judged_on", &entry.judged_on, problems) else {
            continue;
        };
        let owner_reviewed_on = entry
            .owner_reviewed_on
            .and_then(|date| day(&id, "owner_reviewed_on", &date, problems));
        if owner_reviewed_on.is_some_and(|reviewed| reviewed < judged_on) {
            problems.add(JUDGMENTS, &id, "reviewed before it was judged");
        }
        judged.insert(
            id,
            CorpusQuery {
                category: query.category,
                origin: query.origin,
                text: query.text,
                judgment: Judgment {
                    judged_by: entry.judged_by,
                    judged_on,
                    owner_reviewed_on,
                    note: entry.note,
                    grades,
                },
            },
        );
    }
    for id in queries.keys() {
        problems.add(JUDGMENTS, id, "the query has no judgment");
    }
    judged
}

fn check_grades(
    query: &str,
    entries: Vec<GradeEntry>,
    memories: &BTreeMap<MemoryId, CorpusMemory>,
    superseded: &BTreeSet<MemoryId>,
    problems: &mut Problems,
) -> Grades {
    let mut grades = Grades::new();
    for GradeEntry { memory, grade } in entries {
        if grade > MAX_GRADE {
            problems.add(
                JUDGMENTS,
                query,
                format!("{memory} has grade {grade}, above {MAX_GRADE}"),
            );
        }
        if !memories.contains_key(&memory) {
            problems.add(
                JUDGMENTS,
                query,
                format!("grades {memory}, which is absent"),
            );
        }
        // Recall never returns a superseded memory (018 B-7), so a relevant
        // one would hold every score below 1 for a reason that is not recall.
        if grade >= 1 && superseded.contains(&memory) {
            problems.add(
                JUDGMENTS,
                query,
                format!("{memory} is relevant but superseded"),
            );
        }
        if grades.insert(memory, grade).is_some() {
            problems.add(JUDGMENTS, query, format!("grades {memory} twice"));
        }
    }
    grades
}

/// Hold a query to what its category claims to test (B-1).
fn check_category(
    query: &str,
    category: Category,
    grades: &Grades,
    memories: &BTreeMap<MemoryId, CorpusMemory>,
    problems: &mut Problems,
) {
    let relevant = || {
        grades
            .iter()
            .filter(|(_, grade)| **grade >= 1)
            .filter_map(|(id, _)| memories.get(id))
    };
    let any = relevant().next().is_some();
    if category == Category::NoAnswer {
        if any {
            problems.add(JUDGMENTS, query, "no_answer, but a memory is relevant");
        }
        return;
    }
    if !any {
        problems.add(
            JUDGMENTS,
            query,
            "no memory is relevant, so it is no_answer",
        );
        return;
    }
    if category == Category::Superseded && !relevant().any(|memory| memory.supersedes.is_some()) {
        problems.add(
            JUDGMENTS,
            query,
            "superseded, but no relevant memory supersedes another",
        );
    }
    if category == Category::TemporalPreference {
        // The best grade must belong to one memory and it must be strictly
        // the newest of at least two that were graded.
        let graded: Vec<(u8, AicortexTime)> = grades
            .iter()
            .filter_map(|(id, grade)| Some((*grade, memories.get(id)?.created)))
            .collect();
        let best = graded.iter().max();
        let holds = best.is_some_and(|best| {
            graded.len() >= 2
                && graded
                    .iter()
                    .filter(|other| other.0 >= best.0 || other.1 >= best.1)
                    .count()
                    == 1
        });
        if !holds {
            problems.add(
                JUDGMENTS,
                query,
                "temporal_preference needs two graded memories or more, the newest graded highest",
            );
        }
    }
}

/// A TOML date without a time.
fn day(query: &str, field: &str, value: &Datetime, problems: &mut Problems) -> Option<CivilDate> {
    let date = match value {
        Datetime {
            date: Some(date),
            time: None,
            offset: None,
        } => CivilDate::ymd(date.year, date.month, date.day).ok(),
        _ => None,
    };
    if date.is_none() {
        problems.add(
            JUDGMENTS,
            query,
            format!("{field} is {value}, not a day (YYYY-MM-DD)"),
        );
    }
    date
}
