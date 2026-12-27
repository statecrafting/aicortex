//! What is taken out of a query before it is kept (spec 040 B-11, D-28).
//!
//! Three shapes are removed always: email addresses, payment card numbers and
//! telephone numbers. A deployment can add patterns for identifiers of its own,
//! which apply as well and replace none of these. This finds shapes and nothing
//! else: a name, an address or a short reference number stays.
//!
//! A number is removed by how many digits it has, whatever separates them, so
//! a number that is neither a telephone number nor a card goes too. That is the
//! side to err on, because what is kept here is only for measuring recall.

use rahi_types::Error;

/// The longest pattern, in characters.
pub const MAX_PATTERN_CHARS: usize = 128;

/// The fewest digits of a number that is removed. Local telephone numbers have
/// seven.
const MIN_DIGITS: usize = 7;

/// The digits a payment card number can have.
const CARD_DIGITS: std::ops::RangeInclusive<usize> = 13..=19;

/// The most digits a telephone number has (E.164).
const MAX_PHONE_DIGITS: usize = 15;

/// The most separators between two digits of one number.
const MAX_GAP: usize = 3;

/// What one place of a pattern matches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    /// `#`: a digit.
    Digit,
    /// `@`: a letter.
    Letter,
    /// `*`: a letter or a digit.
    Either,
    /// Any other character: itself, in either case.
    Exactly(char),
}

impl Class {
    fn matches(self, character: char) -> bool {
        match self {
            Self::Digit => character.is_numeric(),
            Self::Letter => character.is_alphabetic(),
            Self::Either => character.is_alphanumeric(),
            Self::Exactly(wanted) => wanted.to_lowercase().eq(character.to_lowercase()),
        }
    }

    /// Whether some character could match both.
    fn overlaps(self, other: Self) -> bool {
        match (self, other) {
            (Self::Exactly(character), class) | (class, Self::Exactly(character)) => {
                class.matches(character)
            }
            (Self::Digit, Self::Letter) | (Self::Letter, Self::Digit) => false,
            _ => true,
        }
    }
}

/// One added pattern. `#` is a digit, `@` a letter, `*` either, and `+` after
/// one of these means one or more of it. Everything else stands for itself, so
/// `BK-#+` finds `bk-20391`.
///
/// It is not a regular expression: it is matched in one pass, so no pattern a
/// deployment writes can make a search slow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScrubPattern(Vec<(Class, bool)>);

impl ScrubPattern {
    /// Read a pattern.
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] when it is empty, too long, holds a space at
    /// either end, has a `+` that follows no class, or has a `+` whose class
    /// also matches what comes next, because it would then never match.
    pub fn parse(pattern: &str) -> Result<Self, Error> {
        let refused = |why: &str| Err(Error::Validation(format!("a scrub pattern {why}")));
        if pattern.is_empty() || pattern.trim() != pattern {
            return refused("is not empty and has no space at either end");
        }
        if pattern.chars().count() > MAX_PATTERN_CHARS {
            return refused("is too long");
        }
        let mut places: Vec<(Class, bool)> = Vec::new();
        for character in pattern.chars() {
            let class = match character {
                '#' => Class::Digit,
                '@' => Class::Letter,
                '*' => Class::Either,
                '+' => match places.last_mut() {
                    Some((class, repeats)) if !*repeats && !matches!(class, Class::Exactly(_)) => {
                        *repeats = true;
                        continue;
                    }
                    _ => return refused("has a + that does not follow #, @ or *"),
                },
                other => Class::Exactly(other),
            };
            if let Some((before, true)) = places.last()
                && before.overlaps(class)
            {
                return refused("has a + that would also take what follows it");
            }
            places.push((class, false));
        }
        Ok(Self(places))
    }

    /// How many characters at the start of `text` it matches.
    fn matched(&self, text: &[char]) -> Option<usize> {
        let mut at = 0;
        for (class, repeats) in &self.0 {
            let rest = text.get(at..)?;
            let run = rest.iter().take_while(|c| class.matches(**c)).count();
            if run == 0 {
                return None;
            }
            at += if *repeats { run } else { 1 };
        }
        Some(at)
    }
}

/// A stretch of a text to remove: where it begins and ends, and what stands
/// there instead.
type Span = (usize, usize, &'static str);

/// `text` without the shapes above and without what the added patterns name.
/// Each reads the whole text, so that none cuts what another would have found.
/// Where two overlap, all that either covers goes, and the longer names it.
#[must_use]
pub fn scrub(text: &str, added: &[ScrubPattern]) -> String {
    let text: Vec<char> = text.chars().collect();
    let mut spans: Vec<Span> = Vec::new();
    for pattern in added {
        let found = stretches(&text, |rest| pattern.matched(rest));
        spans.extend(found.map(|(from, to)| (from, to, "[removed]")));
    }
    spans.extend(emails(&text));
    spans.extend(numbers(&text));
    // Of two that begin together the longer comes first.
    spans.sort_by_key(|(from, to, _)| (*from, usize::MAX - to));

    let mut merged: Vec<(Span, usize)> = Vec::new();
    for (from, to, label) in spans {
        match merged.last_mut() {
            Some(((_, end, named), longest)) if from < *end => {
                *end = to.max(*end);
                if to - from > *longest {
                    (*named, *longest) = (label, to - from);
                }
            }
            _ => merged.push(((from, to, label), to - from)),
        }
    }
    let mut out = String::new();
    let mut at = 0;
    for ((from, to, label), _) in merged {
        out.extend(text.get(at..from).unwrap_or_default());
        out.push_str(label);
        at = to;
    }
    out.extend(text.get(at..).unwrap_or_default());
    out
}

/// The stretches of `text` that `matched` measures, from left to right.
fn stretches(
    text: &[char],
    matched: impl Fn(&[char]) -> Option<usize>,
) -> impl Iterator<Item = (usize, usize)> {
    let mut at = 0;
    std::iter::from_fn(move || {
        while let Some(rest) = text.get(at..).filter(|rest| !rest.is_empty()) {
            let from = at;
            match matched(rest).filter(|length| *length > 0) {
                Some(length) => {
                    at += length;
                    return Some((from, at));
                }
                None => at += 1,
            }
        }
        None
    })
}

/// Whether a character can stand in an address before its `@`.
fn local(character: char) -> bool {
    character.is_alphanumeric() || "!#$%&'*+-/=?^_`{|}~.".contains(character)
}

/// Whether a character can stand in a host name.
fn host(character: char) -> bool {
    character.is_alphanumeric() || "-.".contains(character)
}

/// An address is what stands on both sides of an `@`, also without a dot in
/// the host.
fn emails(text: &[char]) -> Vec<Span> {
    let mut found = Vec::new();
    for (at, _) in text
        .iter()
        .enumerate()
        .filter(|(_, c)| matches!(c, '@' | '\u{ff20}'))
    {
        let (before, after) = text.split_at(at);
        let before = before.iter().rev().take_while(|c| local(**c)).count();
        let behind = after.iter().skip(1).take_while(|c| host(**c)).count();
        if before > 0 && behind > 0 {
            found.push((at - before, at + 1 + behind, "[email]"));
        }
    }
    found
}

/// Whether a character may stand between two digits of one number.
fn separates(character: char) -> bool {
    character.is_whitespace()
        || "-./()+".contains(character)
        || ('\u{2010}'..='\u{2015}').contains(&character)
}

/// Whether `text` starts with a calendar date such as 2026-12-26, which has as
/// many digits as a telephone number and is worth keeping.
fn date(text: &[char]) -> Option<usize> {
    const LENGTH: usize = 10;
    let day = text.get(..LENGTH)?;
    let number = |from: usize, to: usize| {
        day.get(from..to)?.iter().try_fold(0_u32, |sum, digit| {
            Some(sum.saturating_mul(10).saturating_add(digit.to_digit(10)?))
        })
    };
    let apart = day.get(4) == Some(&'-') && day.get(7) == Some(&'-');
    let real = (1900..2100).contains(&number(0, 4)?)
        && (1..=12).contains(&number(5, 7)?)
        && (1..=31).contains(&number(8, 10)?);
    let ends = !text.get(LENGTH).is_some_and(|next| next.is_numeric());
    (apart && real && ends).then_some(LENGTH)
}

/// The Luhn check every payment card number passes.
fn luhn(digits: &[u32]) -> bool {
    let sum: u32 = digits
        .iter()
        .rev()
        .enumerate()
        .map(|(place, digit)| match (place % 2, digit * 2) {
            (0, _) => *digit,
            (_, doubled) if doubled > 9 => doubled - 9,
            (_, doubled) => doubled,
        })
        .sum();
    sum.is_multiple_of(10)
}

/// How many characters the number at the start of `text` takes, and its digits.
fn number(text: &[char]) -> (usize, Vec<char>) {
    let (mut end, mut digits, mut gap) = (0, Vec::new(), 0);
    for (at, character) in text.iter().enumerate() {
        if character.is_numeric() {
            digits.push(*character);
            end = at + 1;
            gap = 0;
        } else if separates(*character) && gap < MAX_GAP {
            gap += 1;
        } else {
            break;
        }
    }
    (end, digits)
}

fn numbers(text: &[char]) -> Vec<Span> {
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(rest) = text.get(at..).filter(|rest| !rest.is_empty()) {
        if !rest.first().is_some_and(|first| first.is_numeric()) {
            at += 1;
            continue;
        }
        if let Some(length) = date(rest) {
            at += length;
            continue;
        }
        let (length, digits) = number(rest);
        if let Some(label) = label(&digits) {
            found.push((at, at + length, label));
        }
        at += length;
    }
    found
}

/// What replaces a number with these digits, when it is replaced.
fn label(digits: &[char]) -> Option<&'static str> {
    if digits.len() < MIN_DIGITS {
        return None;
    }
    let values: Option<Vec<u32>> = digits.iter().map(|digit| digit.to_digit(10)).collect();
    if CARD_DIGITS.contains(&digits.len()) && values.is_some_and(|values| luhn(&values)) {
        return Some("[card]");
    }
    if digits.len() <= MAX_PHONE_DIGITS {
        return Some("[phone]");
    }
    Some("[number]")
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn plain(text: &str) -> String {
        scrub(text, &[])
    }

    #[test]
    fn an_email_address_is_removed() {
        for (text, left) in [
            ("mail ann.lee+x@example.com today", "mail [email] today"),
            ("<ann@example.com>, bob@example.org", "<[email]>, [email]"),
            ("ann@localhost", "[email]"),
            ("łucja@przykład.pl", "[email]"),
            ("ann\u{ff20}example.com", "[email]"),
            ("ask @ann about it", "ask @ann about it"),
            ("three @ 5", "three @ 5"),
        ] {
            assert_eq!(plain(text), left);
        }
    }

    #[test]
    fn a_telephone_number_is_removed_however_it_is_written() {
        for number in [
            "+48 601 234 567",
            "(020) 7946-0958",
            "555-1234",
            "020.7946.0958",
            "+1 (555) 010-9999",
            "00441632960961",
            "601\u{2011}234\u{2011}567",
            "٠١٢٣٤٥٦٧٨",
        ] {
            let left = plain(&format!("call {number}, please"));
            let digit = left.chars().any(char::is_numeric);
            assert!(left.contains("[phone]") && !digit, "{left}");
            assert!(left.ends_with(", please"), "{left}");
        }
    }

    #[test]
    fn a_card_number_is_removed_with_what_follows_it() {
        // The issuers' published test number, put together here.
        let card = ["4111", "1111", "1111", "1111"];
        for between in ["", " ", "-", " - "] {
            assert_eq!(plain(&card.join(between)), "[card]");
        }
        // Another of them, in which doubled digits have two digits themselves.
        assert_eq!(plain(&["5555", "5555", "5555", "4444"].join(" ")), "[card]");
        let wrong = ["4111", "1111", "1111", "1112"].join(" ");
        assert_eq!(plain(&wrong), "[number]");
        assert_eq!(plain(&format!("{} 12/27 123", card.join(" "))), "[number]");
    }

    #[test]
    fn dates_and_short_numbers_stay() {
        for text in [
            "what was decided on 2026-12-26?",
            "2026-12-26 10:30",
            "version 0.32.1 on port 8080",
            "ticket 123456",
            "3 boats, 14 people",
        ] {
            assert_eq!(plain(text), text);
        }
        // Not a day of any calendar, or more digits than a date.
        for text in ["2026-13-26", "2026-12-45", "2026-12-261", "3026-12-26"] {
            assert_eq!(plain(text), "[phone]");
        }
    }

    #[test]
    fn an_added_pattern_applies_as_well() {
        let added = [
            ScrubPattern::parse("BK-#+").unwrap(),
            ScrubPattern::parse("@@##").unwrap(),
        ];
        assert_eq!(
            scrub("bk-20391 and ąB12 for ann@example.com", &added),
            "[removed] and [removed] for [email]"
        );
        assert_eq!(scrub("bk- alone, a12", &added), "bk- alone, a12");
        let whole = [ScrubPattern::parse("ref *+").unwrap()];
        assert_eq!(scrub("REF 12345678x!", &whole), "[removed]!");
    }

    /// A pattern that covers a part of an address or a number does not save the
    /// rest of it.
    #[test]
    fn an_added_pattern_cuts_nothing_that_goes_anyway() {
        let of = |pattern: &str| [ScrubPattern::parse(pattern).unwrap()];
        for (pattern, text, left) in [
            (
                "example",
                "mail ann@example.com today",
                "mail [email] today",
            ),
            ("lee", "mail ann.lee@example.com", "mail [email]"),
            ("12", "call 555-1234 now", "call [phone] now"),
            ("ref *+", "ref ann@example.com", "[email]"),
            ("@@@@@@@@@@ *+", "references ann@x.pl", "[removed]"),
            ("#+x", "5551234x", "[removed]"),
        ] {
            assert_eq!(scrub(text, &of(pattern)), left, "{pattern}");
        }
        assert_eq!(plain("ann@b.c1 234 5678"), "[phone]");
        assert_eq!(plain("ann5551234@example.com"), "[email]");
        assert_eq!(plain("ann@one.pl@two.pl"), "[email]");
    }

    #[test]
    fn a_pattern_that_could_not_work_is_refused() {
        let long = "a".repeat(MAX_PATTERN_CHARS + 1);
        for pattern in [
            "", " a", "a ", "+", "a+", "#++", "#+#", "@+x", "*+@", "#+7", &long,
        ] {
            assert!(ScrubPattern::parse(pattern).is_err(), "{pattern:?}");
        }
        for pattern in ["#+@", "#+-#+", "@+ #", &long[1..]] {
            assert!(ScrubPattern::parse(pattern).is_ok(), "{pattern:?}");
        }
    }
}
