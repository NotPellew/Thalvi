//! Validates configured phrase replacements and formats final dictation text.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use regex_syntax::hir::{ClassUnicode, ClassUnicodeRange};
use serde::{Deserialize, Serialize};
use unicode_segmentation::UnicodeSegmentation;

use crate::{numbers, secondary::Language, spoken};

const MAX_REPLACEMENTS: usize = 100;
const MAX_REPLACEMENT_CHARS: usize = 60;

/// Validated whole-word corrections to final dictation text.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Vec<FileReplacement>")]
pub struct Replacements(Vec<Replacement>);

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct Replacement {
    heard: String,
    written: String,
    #[serde(skip)]
    folded: String,
    #[serde(skip)]
    length: usize,
}

struct Match<'a> {
    start: usize,
    end: usize,
    rule: &'a Replacement,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileReplacement {
    heard: String,
    written: String,
}

#[derive(Debug, thiserror::Error)]
enum ReplacementError {
    #[error("Replacements can hold at most {MAX_REPLACEMENTS} entries.")]
    TooMany,
    #[error("Heard phrases must be 1 to {MAX_REPLACEMENT_CHARS} characters.")]
    HeardLength,
    #[error("A heard phrase must contain a letter or digit.")]
    HeardWord,
    #[error("Written replacements must be 1 to {MAX_REPLACEMENT_CHARS} characters.")]
    WrittenLength,
    #[error("Each heard phrase must be unique, ignoring case.")]
    Duplicate,
}

impl Replacements {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Applies matches selected from the source and marks their byte ranges in the output.
    fn apply(&self, source: String) -> (String, Vec<Range<usize>>) {
        if self.is_empty() {
            return (source, Vec::new());
        }

        let mut folded = String::with_capacity(source.len());
        let mut boundaries: Vec<_> = source
            .split_word_bound_indices()
            .map(|(start, segment)| {
                let offset = folded.len();
                folded.extend(segment.chars().map(fold_case));
                (offset, start)
            })
            .collect();
        boundaries.push((folded.len(), source.len()));

        let mut matches = Vec::new();
        for &(offset, start) in &boundaries {
            for rule in &self.0 {
                if folded[offset..].starts_with(&rule.folded)
                    && let Ok(boundary) = boundaries
                        .binary_search_by_key(&(offset + rule.folded.len()), |&(offset, _)| offset)
                {
                    matches.push(Match {
                        start,
                        end: boundaries[boundary].1,
                        rule,
                    });
                }
            }
        }
        if matches.is_empty() {
            return (source, Vec::new());
        }
        matches.sort_unstable_by_key(|found| (Reverse(found.rule.length), found.start));

        let mut selected: BTreeMap<usize, Match<'_>> = BTreeMap::new();
        for found in matches {
            if selected
                .range(..found.end)
                .next_back()
                .is_none_or(|(_, previous)| previous.end <= found.start)
            {
                selected.insert(found.start, found);
            }
        }

        let mut text = String::with_capacity(source.len());
        let mut protected = Vec::with_capacity(selected.len());
        let mut copied = 0;
        for found in selected.into_values() {
            text.push_str(&source[copied..found.start]);
            let start = text.len();
            text.push_str(&found.rule.written);
            protected.push(start..text.len());
            copied = found.end;
        }
        text.push_str(&source[copied..]);
        (text, protected)
    }
}

impl TryFrom<Vec<FileReplacement>> for Replacements {
    type Error = ReplacementError;

    fn try_from(entries: Vec<FileReplacement>) -> Result<Self, Self::Error> {
        if entries.len() > MAX_REPLACEMENTS {
            return Err(ReplacementError::TooMany);
        }
        let mut rules = Vec::with_capacity(entries.len());
        for FileReplacement { heard, written } in entries {
            let length = heard.chars().count();
            if !(1..=MAX_REPLACEMENT_CHARS).contains(&length) {
                return Err(ReplacementError::HeardLength);
            }
            if !heard.chars().any(char::is_alphanumeric) {
                return Err(ReplacementError::HeardWord);
            }
            if !(1..=MAX_REPLACEMENT_CHARS).contains(&written.chars().count()) {
                return Err(ReplacementError::WrittenLength);
            }
            let folded = heard.chars().map(fold_case).collect();
            rules.push(Replacement {
                heard,
                written,
                folded,
                length,
            });
        }
        let mut known = BTreeSet::new();
        if rules.iter().any(|rule| !known.insert(&rule.folded)) {
            return Err(ReplacementError::Duplicate);
        }
        Ok(Self(rules))
    }
}

/// The first code point in the Unicode simple case-folding class.
fn fold_case(character: char) -> char {
    if character.is_ascii() {
        return character.to_ascii_uppercase();
    }
    let mut variants = ClassUnicode::new([ClassUnicodeRange::new(character, character)]);
    variants.case_fold_simple();
    variants
        .ranges()
        .first()
        .map_or(character, ClassUnicodeRange::start)
}

/// Corrects settled text, then interprets spoken commands and numbers in the remaining words.
pub(crate) fn format_final(
    text: String,
    rules: &Replacements,
    digits: bool,
    spoken: spoken::Options,
    language: Option<Language>,
    words: &[String],
) -> numbers::Formatted {
    let numbers = numbers::Grammar::new(language, words, text.is_ascii());
    let (text, protected) = rules.apply(text);
    let (text, protected) = spoken::format(text, protected, spoken, &numbers);
    if digits {
        numbers.format(&text, &protected)
    } else {
        numbers::Formatted { text, rewritten: 0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NAMES: [(&str, &str); 6] = [
        ("get hub", "GitHub"),
        ("GitHub", "Never"),
        ("Neon", "Gemini 4 Neon in Antigravity"),
        ("Terra", "GPT-6.1 Terra in Codex"),
        ("alias", "two"),
        ("gap", " "),
    ];
    type Case = (
        &'static str,
        &'static [(&'static str, &'static str)],
        bool,
        Option<&'static str>,
        &'static str,
    );
    const CASES: &[Case] = &[
        (
            "push to (GET HUB), then githubish.",
            &NAMES,
            true,
            None,
            "push to (GitHub), then githubish.",
        ),
        (
            "ask Neon to review it",
            &NAMES,
            true,
            None,
            "ask Gemini 4 Neon in Antigravity to review it",
        ),
        (
            "hand it to terra.",
            &NAMES,
            true,
            None,
            "hand it to GPT-6.1 Terra in Codex.",
        ),
        (
            "two, then alias, then two.",
            &NAMES,
            true,
            None,
            "2, then two, then 2.",
        ),
        ("two gap three", &NAMES, true, None, "2   3"),
        ("two, then alias.", &NAMES, false, None, "two, then two."),
        (
            "two and get hub",
            &NAMES,
            true,
            Some("es"),
            "two and GitHub",
        ),
        ("zwei und get hub", &NAMES, true, Some("de"), "2 und GitHub"),
        (
            "two and alias",
            &[("alias", "München")],
            true,
            None,
            "2 and München",
        ),
        (
            "two and München",
            &[("münchen", "Munich")],
            true,
            None,
            "two and Munich",
        ),
        (
            "ÄPFEL, Äpfelbaum und Äpfel\u{301}.",
            &[("äpfel", "Apples")],
            true,
            None,
            "Apples, Äpfelbaum und Äpfel\u{301}.",
        ),
        (
            "team’s team",
            &[("team", "group")],
            true,
            None,
            "team’s group",
        ),
        (
            "Σ, ς, σ, \u{212a}.",
            &[("σ", "Sigma"), ("k", "Kelvin")],
            true,
            None,
            "Sigma, Sigma, Sigma, Kelvin.",
        ),
        (
            "red blue green",
            &[("red blue", "Short"), ("blue green", "Long")],
            true,
            None,
            "red Long",
        ),
        (
            "aa bb cc dd ee",
            &[
                ("cc dd ee", "Right"),
                ("aa bb", "Short"),
                ("bb cc dd", "Left"),
            ],
            true,
            None,
            "aa Left ee",
        ),
        (
            "a b c d",
            &[("a b", "Short"), ("a b c", "Long")],
            true,
            None,
            "Long d",
        ),
        (
            "go go go, go go",
            &[("go go", "Go")],
            true,
            None,
            "Go go, Go",
        ),
        (
            "alias tail",
            &[("alias", "new"), ("new tail", "Never")],
            true,
            None,
            "new tail",
        ),
        ("get hub and GitHub", &NAMES, true, None, "GitHub and Never"),
    ];

    /// (said, language, both switches off, only numbers as digits on, both switches on).
    type HashCase = (
        &'static str,
        Option<&'static str>,
        &'static str,
        &'static str,
        &'static str,
    );
    const HASH_CASES: &[HashCase] = &[
        (
            "see hashtag 1195 please",
            None,
            "see #1195 please",
            "see #1195 please",
            "see #1195 please",
        ),
        ("Hashtag, 1195.", None, "#1195.", "#1195.", "#1195."),
        (
            "hashtag eleven ninety five",
            None,
            "#1195",
            "#1195",
            "#1195",
        ),
        ("hashtag one", None, "#1", "#1", "#1"),
        (
            "hashtag twelve thousand five hundred",
            None,
            "#12500",
            "#12500",
            "#12500",
        ),
        (
            "look at PR hash sign 7",
            None,
            "look at PR #7",
            "look at PR #7",
            "look at PR #7",
        ),
        (
            "Hashtag elfhundertfünfundneunzig",
            Some("de"),
            "#1195",
            "#1195",
            "#1195",
        ),
        (
            "see hashtag topic",
            None,
            "see hashtag topic",
            "see hashtag topic",
            "see #topic",
        ),
        (
            "two hashtags",
            None,
            "two hashtags",
            "2 hashtags",
            "2 hashtags",
        ),
        // Never a time, a year range or a grouped number, spoken or already written.
        ("hashtag three thirty", None, "#330", "#330", "#330"),
        ("hashtag twelve oh five", None, "#1205", "#1205", "#1205"),
        ("hashtag thirty five fifty", None, "#3550", "#3550", "#3550"),
        ("hashtag twelve hundred", None, "#1200", "#1200", "#1200"),
        ("hashtag 12,500", None, "#12500", "#12500", "#12500"),
        ("Hashtag 12.500", Some("de"), "#12500", "#12500", "#12500"),
        ("hashtag 3:30", None, "#330", "#330", "#330"),
        (
            "Hashtag zwölftausendfünfhundert",
            Some("de"),
            "#12500",
            "#12500",
            "#12500",
        ),
        (
            "Hashtag elf fünfundneunzig",
            Some("de"),
            "#1195",
            "#1195",
            "#1195",
        ),
        ("Hashtag eins", Some("de"), "#1", "#1", "#1"),
        ("Hashtag drei Uhr", Some("de"), "#3 Uhr", "#3 Uhr", "#3 Uhr"),
        ("hashtag 1195", Some("es"), "#1195", "#1195", "#1195"),
        // The words around the number keep their own rules and punctuation.
        (
            "hashtag five, hashtag six and seven",
            None,
            "#5, #6 and seven",
            "#5, #6 and 7",
            "#5, #6 and 7",
        ),
        (
            "hashtag five point out two bugs",
            None,
            "#5 point out two bugs",
            "#5 point out 2 bugs",
            "#5 point out 2 bugs",
        ),
        (
            "hashtag five first",
            None,
            "#5 first",
            "#5 first",
            "#5 first",
        ),
        ("hashtag two point five", None, "#2.5", "#2.5", "#2.5"),
        (
            "Hashtag fünf Komma zwei",
            Some("de"),
            "#5 Komma zwei",
            "#5 Komma 2",
            "#5, 2",
        ),
        // Not directly followed by a number.
        ("hashtag 5G", None, "hashtag 5G", "hashtag 5G", "#5G"),
        (
            "hashtag a topic",
            None,
            "hashtag a topic",
            "hashtag a topic",
            "#a topic",
        ),
        (
            "hashtag twenty second",
            None,
            "hashtag twenty second",
            "hashtag twenty second",
            "#twenty second",
        ),
        (
            "Hashtag ein Thema",
            Some("de"),
            "Hashtag ein Thema",
            "Hashtag ein Thema",
            "#ein Thema",
        ),
        (
            "Is it a hashtag? 5 people asked",
            None,
            "Is it a hashtag? 5 people asked",
            "Is it a hashtag? 5 people asked",
            "Is it a #5 people asked",
        ),
        // A replacement's own text is never read as the command or its number.
        (
            "hashtag alias, my tag 5",
            None,
            "hashtag two, hashtag 5",
            "hashtag two, hashtag 5",
            "#two, hashtag 5",
        ),
        // The other symbols stay opt-in.
        (
            "hashtag five comma slash",
            None,
            "#5 comma slash",
            "#5 comma slash",
            "#5,/",
        ),
    ];

    #[test]
    fn a_hashtag_before_a_number_is_written_as_plain_digits_whatever_the_switches() {
        let rules: Replacements = serde_json::from_value(json!([
            {"heard": "alias", "written": "two"},
            {"heard": "my tag", "written": "hashtag"},
        ]))
        .unwrap();
        let mut mismatches = Vec::new();
        for &(said, language, off, digits_only, on) in HASH_CASES {
            let language = language.and_then(|code| Language::parse(code).unwrap());
            for (digits, symbols, expected) in [
                (false, false, off),
                (true, false, digits_only),
                (true, true, on),
            ] {
                let spoken = spoken::Options {
                    formatting: false,
                    symbols,
                };
                let actual =
                    format_final(said.to_owned(), &rules, digits, spoken, language, &[]).text;
                if actual != expected {
                    mismatches.push((said, digits, symbols, expected, actual));
                }
            }
        }
        assert!(
            mismatches.is_empty(),
            "(said, digits, symbols, expected, actual): {mismatches:#?}"
        );
    }

    #[test]
    fn final_text_replaces_whole_words_once_and_formats_only_unprotected_numbers() {
        let mut mismatches = Vec::new();
        for &(said, rules, digits, language, expected) in CASES {
            let rules: Replacements = serde_json::from_value(json!(
                rules
                    .iter()
                    .map(|(heard, written)| json!({"heard": heard, "written": written}))
                    .collect::<Vec<_>>()
            ))
            .unwrap();
            let language = language.and_then(|code| Language::parse(code).unwrap());
            let actual = format_final(
                said.to_owned(),
                &rules,
                digits,
                spoken::Options::default(),
                language,
                &[],
            )
            .text;
            if actual != expected {
                mismatches.push((said, expected, actual));
            }
        }
        assert!(
            mismatches.is_empty(),
            "(said, expected, actual): {mismatches:#?}"
        );
    }
}
