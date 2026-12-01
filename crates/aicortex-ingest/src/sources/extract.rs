//! The deterministic extractor for transcripts (spec 031 B-3, D-1, D-7).
//!
//! A transcript yields decisions, corrections, stated preferences, and facts
//! about people and projects; pleasantries, restatements, and fenced code are
//! discarded. The rule set is data ([`RuleSet`], `rules/transcript.json`) and
//! is checked against a committed fixture corpus
//! (`testdata/extraction/corpus.json`), so a change to a rule is a change to a
//! visible, tested file. No model is involved: the same message always yields
//! the same sentences, in the same order (B-8).
//!
//! The extractor reads one message at a time and returns sentences of that
//! message and nothing else, so each derived candidate has one author.

use std::collections::BTreeSet;
use std::sync::OnceLock;

use aicortex_types::MemoryKind;
use serde::Deserialize;

/// The built-in rule set, as committed.
pub const BUILTIN: &str = include_str!("../../rules/transcript.json");

/// The name an extraction is recorded under in `Provenance::extractor`.
pub const EXTRACTOR: &str = "transcript-rules";

/// Who said a message, as the rules see it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Speaker {
    /// The user.
    User,
    /// An assistant.
    Assistant,
    /// Anyone else.
    Participant,
}

impl Speaker {
    /// The speaker a role string names.
    #[must_use]
    pub fn of(role: &str) -> Self {
        match role {
            "user" => Self::User,
            "assistant" => Self::Assistant,
            _ => Self::Participant,
        }
    }
}

/// One sentence worth keeping.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Extracted {
    /// The rule that kept it.
    pub rule: String,
    /// The kind the rule gives it.
    pub kind: MemoryKind,
    /// The sentence, as the message wrote it.
    pub text: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleData {
    id: String,
    kind: String,
    authors: Vec<String>,
    #[serde(default)]
    starts: Vec<String>,
    #[serde(default)]
    contains: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SetData {
    version: String,
    min_words: usize,
    max_chars: usize,
    max_per_message: usize,
    pleasantries: Vec<String>,
    restatements: Vec<String>,
    rules: Vec<RuleData>,
}

#[derive(Debug)]
struct Rule {
    id: String,
    kind: MemoryKind,
    authors: Vec<Speaker>,
    starts: Vec<String>,
    contains: Vec<String>,
}

/// A validated rule set.
#[derive(Debug)]
pub struct RuleSet {
    version: String,
    min_words: usize,
    max_chars: usize,
    max_per_message: usize,
    pleasantries: Vec<String>,
    restatements: Vec<String>,
    rules: Vec<Rule>,
}

impl RuleSet {
    /// The rule set shipped in the binary.
    #[must_use]
    pub fn builtin() -> &'static Self {
        static SET: OnceLock<RuleSet> = OnceLock::new();
        SET.get_or_init(|| {
            Self::parse(BUILTIN).unwrap_or_else(|why| unreachable!("the committed rules: {why}"))
        })
    }

    /// Validate a rule set written as JSON.
    ///
    /// # Errors
    ///
    /// A message naming what is wrong: unreadable JSON, an unknown kind or
    /// author, a rule with no phrase, or a repeated rule id.
    pub fn parse(json: &str) -> Result<Self, String> {
        let data: SetData = serde_json::from_str(json).map_err(|error| error.to_string())?;
        let mut ids = BTreeSet::new();
        let mut rules = Vec::new();
        for rule in data.rules {
            if !ids.insert(rule.id.clone()) {
                return Err(format!("the rule {} appears twice", rule.id));
            }
            let kind = MemoryKind::all()
                .into_iter()
                .find(|kind| kind.label() == rule.kind)
                .ok_or_else(|| format!("the rule {} names no kind {}", rule.id, rule.kind))?;
            let authors = rule
                .authors
                .iter()
                .map(|author| match author.as_str() {
                    "user" => Ok(Speaker::User),
                    "assistant" => Ok(Speaker::Assistant),
                    "participant" => Ok(Speaker::Participant),
                    other => Err(format!("the rule {} names no author {other}", rule.id)),
                })
                .collect::<Result<Vec<_>, _>>()?;
            if rule.starts.is_empty() && rule.contains.is_empty() {
                return Err(format!("the rule {} has no phrase", rule.id));
            }
            let starts = phrases(&rule.starts, &rule.id)?;
            let contains = phrases(&rule.contains, &rule.id)?;
            rules.push(Rule {
                id: rule.id,
                kind,
                authors,
                starts,
                contains,
            });
        }
        Ok(Self {
            version: data.version,
            min_words: data.min_words,
            max_chars: data.max_chars,
            max_per_message: data.max_per_message,
            pleasantries: phrases(&data.pleasantries, "pleasantries")?,
            restatements: phrases(&data.restatements, "restatements")?,
            rules,
        })
    }

    /// The rule set's version, which names the extractor in provenance.
    #[must_use]
    pub fn version(&self) -> &str {
        &self.version
    }

    /// The sentences of one message worth keeping, in message order, each
    /// once.
    #[must_use]
    pub fn extract(&self, speaker: Speaker, message: &str) -> Vec<Extracted> {
        let mut kept = Vec::new();
        let mut seen = BTreeSet::new();
        for sentence in sentences(&strip_code(message)) {
            if kept.len() >= self.max_per_message {
                break;
            }
            let text = normal(&sentence);
            if text.split_whitespace().count() < self.min_words
                || sentence.chars().count() > self.max_chars
                || self
                    .pleasantries
                    .iter()
                    .any(|p| starts_with_phrase(&text, p))
                || self
                    .restatements
                    .iter()
                    .any(|p| starts_with_phrase(&text, p))
            {
                continue;
            }
            let Some(rule) = self.rules.iter().find(|rule| {
                rule.authors.contains(&speaker)
                    && (rule.starts.iter().any(|p| starts_with_phrase(&text, p))
                        || rule.contains.iter().any(|p| contains_phrase(&text, p)))
            }) else {
                continue;
            };
            if seen.insert(text) {
                kept.push(Extracted {
                    rule: rule.id.clone(),
                    kind: rule.kind,
                    text: sentence,
                });
            }
        }
        kept
    }
}

/// Lower case, typographic apostrophes folded to `'`, whitespace collapsed
/// to single spaces. Punctuation is kept.
fn fold(text: &str) -> String {
    // Every code point of a lower case form is kept: some characters lower
    // to more than one (U+0130 to `i` and a combining dot).
    let folded: String = text
        .chars()
        .map(|c| match c {
            '\u{2019}' | '\u{2018}' => '\'',
            other => other,
        })
        .flat_map(char::to_lowercase)
        .collect();
    folded.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A sentence in its normal form: folded, without leading or trailing
/// punctuation.
fn normal(text: &str) -> String {
    fold(text)
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_owned()
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '\''
}

fn starts_with_phrase(text: &str, phrase: &str) -> bool {
    text.strip_prefix(phrase)
        .is_some_and(|rest| rest.chars().next().is_none_or(|c| !is_word(c)))
        // A phrase ending in punctuation (`decision:`) needs no boundary.
        || (!phrase.ends_with(is_word) && text.starts_with(phrase))
}

fn contains_phrase(text: &str, phrase: &str) -> bool {
    text.match_indices(phrase).any(|(at, _)| {
        let before = text.get(..at).and_then(|t| t.chars().next_back());
        let after = text.get(at + phrase.len()..).and_then(|t| t.chars().next());
        before.is_none_or(|c| !is_word(c)) && after.is_none_or(|c| !is_word(c))
    })
}

/// Phrases folded as sentences are, keeping their own punctuation, so
/// `decision:` matches only a sentence that starts with that label, never
/// one that starts with the word. A phrase with no letter or digit would
/// match every sentence, so a rule set holding one is refused.
fn phrases(list: &[String], owner: &str) -> Result<Vec<String>, String> {
    list.iter()
        .map(|phrase| {
            let normal = fold(phrase);
            if !normal.chars().any(char::is_alphanumeric) {
                Err(format!("{owner} holds a phrase with no words: {phrase:?}"))
            } else {
                Ok(normal)
            }
        })
        .collect()
}

/// The message without its fenced code blocks (an unclosed fence runs to the
/// end of the message).
fn strip_code(message: &str) -> String {
    let mut out = String::new();
    let mut fence = super::Fence::default();
    for line in message.lines() {
        if fence.at(line) || fence.open() {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// Sentences: split on line ends, then after `.`, `!` or `?` that precede
/// whitespace; list markers are dropped.
fn sentences(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        let line = line
            .trim_start_matches(['-', '*', '>', '#'])
            .trim_start()
            .trim_start_matches(|c: char| c.is_ascii_digit())
            .trim_start_matches(['.', ')'])
            .trim_start();
        let mut start = 0;
        let mut previous: Option<(usize, char)> = None;
        for (at, c) in line.char_indices() {
            if let Some((p, pc)) = previous
                && matches!(pc, '.' | '!' | '?')
                && c.is_whitespace()
                && let Some(done) = line.get(start..p + pc.len_utf8())
            {
                push(&mut out, done);
                start = at;
            }
            previous = Some((at, c));
        }
        if let Some(rest) = line.get(start..) {
            push(&mut out, rest);
        }
    }
    out
}

fn push(out: &mut Vec<String>, sentence: &str) {
    let sentence = sentence.trim();
    if !sentence.is_empty() {
        out.push(sentence.to_owned());
    }
}

#[cfg(test)]
mod fold_tests {
    use super::fold;

    #[test]
    fn folding_keeps_every_code_point_of_a_lower_case_form() {
        assert_eq!(fold("\u{130}STANBUL"), "i\u{307}stanbul");
        assert_eq!(fold("We\u{2019}re  GOING"), "we're going");
        assert_eq!(fold("Decision:"), "decision:");
    }
}
