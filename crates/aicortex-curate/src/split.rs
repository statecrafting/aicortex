//! Splitting a text into atomic claims (spec 034 B-2): deterministic, on
//! section and sentence boundaries, and no word is lost.

/// The most parts one text is aimed at. A longer text gets longer parts, so
/// that one memory's parts fit one transaction.
const PARTS: usize = 32;

/// Split `text` into parts of at least `min` and at most `max` bytes where its
/// sentences allow it. A short sentence joins the next one, and a part never
/// exceeds the maximum: a sentence that does is cut between words.
///
/// The parts in order are the whole text without the whitespace between them.
#[must_use]
pub fn split(text: &str, min: usize, max: usize) -> Vec<&str> {
    let min = min.max(1).max(text.len() / PARTS);
    let max = max.max(min.saturating_mul(2));
    let mut parts: Vec<(usize, usize)> = Vec::new();
    let mut open: Option<(usize, usize)> = None;
    for (start, end) in sentences(text) {
        for (start, end) in cut(text, start, end, max) {
            open = match open {
                Some((from, to)) if to - from < min && end - from <= max => Some((from, end)),
                Some(done) => {
                    parts.push(done);
                    Some((start, end))
                }
                None => Some((start, end)),
            };
        }
    }
    if let Some((start, end)) = open {
        match parts.last_mut() {
            Some(last) if end - start < min && end - last.0 <= max => last.1 = end,
            _ => parts.push((start, end)),
        }
    }
    parts
        .into_iter()
        .filter_map(|(start, end)| text.get(start..end))
        .collect()
}

/// The sentences of `text` as trimmed byte ranges. One ends at a blank line,
/// before a heading or a list item, after a heading, and at a full stop,
/// question or exclamation mark that whitespace and no small letter follow,
/// unless the stop is that of an [`abbreviated`] word.
fn sentences(text: &str) -> Vec<(usize, usize)> {
    let mut found = Vec::new();
    let mut start = 0;
    let mut push = |start: usize, end: usize| {
        let piece = text.get(start..end).unwrap_or_default();
        let from = start + (piece.len() - piece.trim_start().len());
        let trimmed = piece.trim();
        if !trimmed.is_empty() {
            found.push((from, from + trimmed.len()));
        }
    };
    let mut ended = false;
    for (at, char) in text.char_indices() {
        let rest = text.get(at + char.len_utf8()..).unwrap_or_default();
        let boundary = match char {
            '\n' => {
                let next = rest.split('\n').next().unwrap_or_default().trim();
                let line = text.get(start..at).unwrap_or_default().trim_start();
                next.is_empty() || line.starts_with('#') || begins_item(next)
            }
            '。' | '！' | '？' => true,
            char if char.is_whitespace() => {
                ended && !rest.trim_start().starts_with(char::is_lowercase)
            }
            _ => false,
        };
        if boundary {
            push(start, at + char.len_utf8());
            start = at + char.len_utf8();
        }
        ended = matches!(char, '!' | '?')
            || char == '.' && !abbreviated(text.get(start..at).unwrap_or_default())
            || ended && matches!(char, '"' | '\'' | ')' | ']' | '”' | '’' | '»');
    }
    push(start, text.len());
    found
}

/// Titles written with a stop that a name follows.
const TITLES: [&str; 12] = [
    "Dr", "Mr", "Mrs", "Ms", "Prof", "Rev", "Gen", "Col", "Capt", "Lt", "Sgt", "St",
];

/// Whether `text` ends in a title or a single capital, so that a stop after it
/// is part of the word: "Dr.", "J.", "U.S.". A sentence that does end there is
/// joined with the next one, which loses nothing.
fn abbreviated(text: &str) -> bool {
    let word = text
        .rsplit(|char: char| !char.is_alphanumeric())
        .next()
        .unwrap_or_default();
    let mut chars = word.chars();
    TITLES.contains(&word) || chars.next().is_some_and(char::is_uppercase) && chars.next().is_none()
}

/// Whether a line is a heading or a list item.
fn begins_item(line: &str) -> bool {
    let digits = line.trim_start_matches(|char: char| char.is_ascii_digit());
    line.starts_with('#')
        || ["- ", "* ", "+ ", "• "]
            .iter()
            .any(|mark| line.starts_with(mark))
        || digits.len() < line.len() && (digits.starts_with(". ") || digits.starts_with(") "))
}

/// Cut a range longer than `max` bytes at the last whitespace of its second
/// half that fits, or at a character when it has none.
fn cut(text: &str, mut start: usize, end: usize, max: usize) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    while end - start > max {
        let mut limit = start + max;
        while !text.is_char_boundary(limit) {
            limit -= 1;
        }
        let head = text.get(start..limit).unwrap_or_default();
        let at = head
            .rfind(char::is_whitespace)
            .filter(|at| *at > max / 2)
            .map_or(limit, |at| start + at);
        if at <= start {
            break;
        }
        ranges.push((start, at));
        let rest = text.get(at..end).unwrap_or_default();
        start = at + (rest.len() - rest.trim_start().len());
    }
    if start < end {
        ranges.push((start, end));
    }
    ranges
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn squeeze(text: &str) -> String {
        text.split_whitespace().collect()
    }

    #[test]
    fn it_splits_on_sentences_and_sections_and_joins_short_ones() {
        let text = "# Move\nThe office moves to Oslo in May. Dr. Berg said so, e.g. on \
                    Monday! Yes.\n\nRent is paid until June:\n- the lease ends then\n- the \
                    deposit comes back";
        assert_eq!(
            split(text, 20, 80),
            [
                "# Move\nThe office moves to Oslo in May.",
                "Dr. Berg said so, e.g. on Monday!",
                "Yes.\n\nRent is paid until June:",
                "- the lease ends then",
                "- the deposit comes back",
            ]
        );
        // A line that only wraps is no boundary.
        assert_eq!(split("one\ntwo three", 1, 80), ["one\ntwo three"]);
        assert_eq!(split(" \n ", 1, 80), [""; 0]);
    }

    #[test]
    fn a_title_or_an_initial_ends_no_sentence() {
        for text in [
            "We spoke with Dr. Berg about the lease.",
            "He served in the U.S. Army until May.",
            "The note is by (J. R. Smith) and by Prof. Lie.",
        ] {
            assert_eq!(split(text, 1, 600), [text]);
        }
        assert_eq!(split("Ask the doctor. Then go.", 1, 600).len(), 2);
        assert_eq!(split("It is in Oslo! Dr. Lie left.", 1, 600).len(), 2);
    }

    #[test]
    fn no_word_is_lost_and_the_bounds_hold() {
        let long = "word ".repeat(300);
        let solid = "ø".repeat(900);
        let mixed = format!("Short. {long}\n\n{solid} End. 東京は大きい。大阪も大きい。");
        let many = "This is one sentence of many. ".repeat(2000);
        for text in [long.as_str(), &solid, &mixed, &many] {
            for (min, max) in [(80, 600), (1, 2), (0, 0)] {
                let parts = split(text, min, max);
                assert_eq!(squeeze(&parts.concat()), squeeze(text));
                assert!(parts.len() <= 3 * PARTS, "{}", parts.len());
                let most = max.max(2 * min.max(1).max(text.len() / PARTS));
                assert!(parts.iter().all(|part| part.len() <= most.max(4)));
                assert_eq!(parts, split(text, min, max));
            }
        }
    }
}
