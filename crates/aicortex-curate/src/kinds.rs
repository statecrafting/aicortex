//! The kind a memory's own text names (spec 034 B-4, D-43).

use aicortex_types::MemoryKind;

/// The words a text may open with, before a colon, and the kind each names.
///
/// Not here are a reference, a person note and a correction: a digest is a
/// reference, and the other two say something about another record or person
/// that one word does not.
const NAMES: [(&str, MemoryKind); 6] = [
    ("observation", MemoryKind::Observation),
    ("fact", MemoryKind::Fact),
    ("preference", MemoryKind::Preference),
    ("decision", MemoryKind::Decision),
    ("task", MemoryKind::Task),
    ("todo", MemoryKind::Task),
];

/// The kind `text` names for itself: it opens with one of [`NAMES`], a colon, a
/// space and something more.
pub(crate) fn named_kind(text: &str) -> Option<MemoryKind> {
    let (name, rest) = text.split_once(':')?;
    if !rest.starts_with(char::is_whitespace) || rest.trim().is_empty() {
        return None;
    }
    NAMES
        .iter()
        .find(|(word, _)| name.eq_ignore_ascii_case(word))
        .map(|(_, kind)| *kind)
}

#[cfg(test)]
mod tests {
    use super::named_kind;
    use aicortex_types::MemoryKind;

    /// B-4, D-43: only a name at the very start, before a colon, is read.
    #[test]
    fn b4_only_a_name_that_opens_the_text_is_a_kind() {
        for (text, kind) in [
            ("Decision: we ship on Friday.", MemoryKind::Decision),
            ("TODO: renew the badge", MemoryKind::Task),
            ("task:\nrenew the badge", MemoryKind::Task),
            ("Preference: short answers", MemoryKind::Preference),
            ("Fact: the door is blue", MemoryKind::Fact),
            ("Observation: the door was open", MemoryKind::Observation),
        ] {
            assert_eq!(named_kind(text), Some(kind), "{text}");
        }
        for text in [
            "We made a decision: ship on Friday.",
            "Decision we ship on Friday.",
            "Decision:",
            "Decision: ",
            "decision:ship",
            "Decisions: none",
            "No decision: we wait.",
            "Correction: the door is red",
            "Reference: the handbook",
            "Note: the door is blue",
            "",
        ] {
            assert_eq!(named_kind(text), None, "{text}");
        }
    }
}
