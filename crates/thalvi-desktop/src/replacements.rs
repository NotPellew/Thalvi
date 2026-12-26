//! Validates configured phrase replacements and formats final dictation text.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use regex_syntax::hir::{ClassUnicode, ClassUnicodeRange};
use serde::{Deserialize, Serialize};
use unicode_segmentation::UnicodeSegmentation;

use crate::host::{App, WindowApp};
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
    /// The key of an `apps` entry this replacement is limited to; `None` means every app.
    #[serde(skip_serializing_if = "Option::is_none")]
    app: Option<String>,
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
    #[serde(default)]
    app: Option<String>,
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
    #[error("Each heard phrase must be unique, ignoring case, within one app.")]
    Duplicate,
}

impl Replacements {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Every app a replacement names, for cross-validation against the configured apps.
    pub fn app_names(&self) -> impl Iterator<Item = &str> {
        self.0.iter().filter_map(|rule| rule.app.as_deref())
    }

    /// Applies matches selected from the source and marks their byte ranges in the output.
    ///
    /// A rule applies when it has no `app`, or when its app owns `window`. With no bound window,
    /// only rules without an app apply. For the same `heard`, an app's rule beats the global one.
    fn apply(
        &self,
        source: String,
        window: Option<&WindowApp>,
        apps: &BTreeMap<String, App>,
    ) -> (String, Vec<Range<usize>>) {
        if self.is_empty() {
            return (source, Vec::new());
        }

        let applicable: Vec<&Replacement> = self
            .0
            .iter()
            .filter(|rule| match &rule.app {
                None => true,
                Some(name) => window.is_some_and(|window| {
                    apps.get(name).is_some_and(|app| app.owns(window))
                }),
            })
            .collect();
        if applicable.is_empty() {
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
            for rule in &applicable {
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

        // Expand each match to take in the words of its own written name said beside it.
        let mut matches = expand_matches(matches, &source);

        // Longest heard wins; for the same heard and start, an app's rule beats the global one.
        matches.sort_unstable_by_key(|found| {
            (
                Reverse(found.rule.length),
                found.start,
                found.rule.app.is_none(),
            )
        });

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
        for FileReplacement {
            heard,
            written,
            app,
        } in entries
        {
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
                app,
                folded,
                length,
            });
        }
        // Unique ignoring case within one app, and within the global entries.
        let mut known = BTreeSet::new();
        if rules
            .iter()
            .any(|rule| !known.insert((&rule.app, &rule.folded)))
        {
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

/// Splits text into words on spaces and hyphens, for comparing a written name with what was said.
fn words_of(text: &str) -> Vec<&str> {
    text.split([' ', '-'])
        .filter(|word| !word.is_empty())
        .collect()
}

/// The numeric value of one word, for comparing a written number with what was said.
/// Handles digits, English and German number words, and "for"=4, "to"/"too"=2.
fn number_word_value(word: &str) -> Option<f64> {
    let lower = word.to_lowercase();
    if let Ok(value) = lower.parse::<f64>() {
        return Some(value);
    }
    match lower.as_str() {
        "for" => return Some(4.0),
        "to" | "too" => return Some(2.0),
        _ => {}
    }
    const WORDS: &[(&str, f64)] = &[
        ("zero", 0.0),
        ("one", 1.0),
        ("two", 2.0),
        ("three", 3.0),
        ("four", 4.0),
        ("five", 5.0),
        ("six", 6.0),
        ("seven", 7.0),
        ("eight", 8.0),
        ("nine", 9.0),
        ("ten", 10.0),
        ("eleven", 11.0),
        ("twelve", 12.0),
        ("thirteen", 13.0),
        ("fourteen", 14.0),
        ("fifteen", 15.0),
        ("sixteen", 16.0),
        ("seventeen", 17.0),
        ("eighteen", 18.0),
        ("nineteen", 19.0),
        ("twenty", 20.0),
        ("null", 0.0),
        ("eins", 1.0),
        ("ein", 1.0),
        ("zwei", 2.0),
        ("drei", 3.0),
        ("vier", 4.0),
        ("fünf", 5.0),
        ("sechs", 6.0),
        ("sieben", 7.0),
        ("acht", 8.0),
        ("neun", 9.0),
        ("zehn", 10.0),
        ("elf", 11.0),
        ("zwölf", 12.0),
    ];
    WORDS
        .iter()
        .find_map(|(known, value)| (lower == *known).then_some(*value))
}

/// Tries to match the written word against the source words starting at `at`.
/// Returns the number of source words consumed, or `None` when they differ.
/// A written number also matches the same number said as words, with "point" or "Punkt"
/// for a decimal point, in either word order (the source words may be reversed for the
/// "before" context).
fn match_written_word(written: &str, source: &[&str], at: usize) -> Option<usize> {
    let first = *source.get(at)?;
    if written.eq_ignore_ascii_case(first) {
        return Some(1);
    }
    let written_value = number_word_value(written)?;
    if let Some(source_value) = number_word_value(first)
        && written_value == source_value
    {
        return Some(1);
    }
    // A decimal: a number word, "point" or "Punkt", then another number word.
    // The integer and fraction may appear in either order (the source is reversed
    // for the "before" context), so try both.
    let separator = source.get(at + 1)?.to_lowercase();
    if separator == "point" || separator == "punkt" {
        let a = number_word_value(first)?;
        let b = number_word_value(source.get(at + 2)?)?;
        for (integer, fraction) in [(a, b), (b, a)] {
            let combined = format!("{}.{}", integer as i64, fraction as i64)
                .parse::<f64>()
                .ok()?;
            if written_value == combined {
                return Some(3);
            }
        }
    }
    None
}

/// Tries to match every written word against the source words, closest to the match first.
/// Returns the number of source words consumed, or `None` when any word differs.
fn match_context(written: &[&str], source: &[&str]) -> Option<usize> {
    let mut written_at = 0;
    let mut source_at = 0;
    while written_at < written.len() {
        let consumed = match_written_word(written[written_at], source, source_at)?;
        written_at += 1;
        source_at += consumed;
    }
    Some(source_at)
}

/// Expands each match to also consume the words of its own written name said directly beside it,
/// so a name said in full is written once. Each side is decided on its own; words that do not
/// match stay as ordinary text.
fn expand_matches<'a>(matches: Vec<Match<'a>>, source: &str) -> Vec<Match<'a>> {
    // Word spans of the source, as (byte start, byte end, word).
    let words: Vec<(usize, usize, &str)> = source
        .split_word_bound_indices()
        .filter(|(_, segment)| segment.chars().any(char::is_alphanumeric))
        .map(|(start, segment)| (start, start + segment.len(), segment))
        .collect();
    if words.is_empty() {
        return matches;
    }

    matches
        .into_iter()
        .map(|found| {
            let written_words = words_of(&found.rule.written);
            let heard_words = words_of(&found.rule.heard);
            if heard_words.is_empty() || written_words.len() <= heard_words.len() {
                return found;
            }

            // Byte range to word indices: the first word at or after `start`, the last before `end`.
            let Some(first_word) = words.iter().position(|(start, _, _)| *start >= found.start)
            else {
                return found;
            };
            let Some(end_word) = words.iter().rposition(|(_, end, _)| *end <= found.end) else {
                return found;
            };
            if first_word > end_word {
                return found;
            }

            // The source words directly before and after the match, closest first.
            let before: Vec<&str> = words[..first_word]
                .iter()
                .rev()
                .map(|(_, _, word)| *word)
                .collect();
            let after: Vec<&str> = words[end_word + 1..]
                .iter()
                .map(|(_, _, word)| *word)
                .collect();

            // Find the occurrence of the heard words inside the written words that takes in
            // the most surrounding words said in the dictation.
            let mut best: Option<(usize, usize, usize, usize)> = None;
            for at in 0..=written_words.len() - heard_words.len() {
                if !written_words[at..at + heard_words.len()]
                    .iter()
                    .zip(&heard_words)
                    .all(|(written, heard)| written.eq_ignore_ascii_case(heard))
                {
                    continue;
                }
                let written_before: Vec<&str> =
                    written_words[..at].iter().rev().copied().collect();
                let written_after = &written_words[at + heard_words.len()..];

                let before_taken = match_context(&written_before, &before);
                let after_taken = match_context(written_after, &after);
                // A side with no written words is trivially matched and takes nothing.
                let before_ok = written_before.is_empty() || before_taken.is_some();
                let after_ok = written_after.is_empty() || after_taken.is_some();
                if !before_ok && !after_ok {
                    continue;
                }
                let taken = before_taken.unwrap_or(0) + after_taken.unwrap_or(0);
                if best.is_none_or(|(best_taken, _, _, _)| taken > best_taken) {
                    best = Some((
                        taken,
                        at,
                        before_taken.unwrap_or(0),
                        after_taken.unwrap_or(0),
                    ));
                }
            }

            let Some((_, _, before_taken, after_taken)) = best else {
                return found;
            };
            let new_start = if before_taken > 0 {
                words[first_word - before_taken].0
            } else {
                found.start
            };
            let new_end = if after_taken > 0 {
                words[end_word + after_taken].1
            } else {
                found.end
            };
            Match {
                start: new_start,
                end: new_end,
                rule: found.rule,
            }
        })
        .collect()
}

/// Corrects settled text, then interprets spoken commands and numbers in the remaining words.
pub(crate) fn format_final(
    text: String,
    rules: &Replacements,
    digits: bool,
    spoken: spoken::Options,
    language: Option<Language>,
    words: &[String],
    window: Option<&WindowApp>,
    apps: &BTreeMap<String, App>,
) -> numbers::Formatted {
    let numbers = numbers::Grammar::new(language, words, text.is_ascii());
    let (text, protected) = rules.apply(text, window, apps);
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
    use std::collections::BTreeMap;

    fn no_apps() -> BTreeMap<String, App> {
        BTreeMap::new()
    }

    fn apps_with(names: &[&str]) -> BTreeMap<String, App> {
        names
            .iter()
            .map(|name| {
                (
                    name.to_string(),
                    App {
                        classes: vec![name.to_string()],
                        executables: vec![],
                        shortcut: None,
                        references: None,
                    },
                )
            })
            .collect()
    }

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
                let actual = format_final(
                    said.to_owned(),
                    &rules,
                    digits,
                    spoken,
                    language,
                    &[],
                    None,
                    &no_apps(),
                )
                .text;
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
                None,
                &no_apps(),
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

    /// The full-name cases: a name said in full, or partly, is written once.
    #[test]
    fn a_name_said_in_full_is_written_once() {
        let rules: Replacements = serde_json::from_value(json!([
            {"heard": "Neon", "written": "Gemini 4 Neon in Antigravity"},
            {"heard": "Terra", "written": "GPT-6.1 Terra in Codex"},
        ]))
        .unwrap();
        let cases = [
            ("use neon", "use Gemini 4 Neon in Antigravity"),
            (
                "use Gemini 4 Neon in Antigravity",
                "use Gemini 4 Neon in Antigravity",
            ),
            ("use Gemini for Neon", "use Gemini 4 Neon in Antigravity"),
            ("Gemini 4 Neon", "Gemini 4 Neon in Antigravity"),
            ("Neon in Antigravity", "Gemini 4 Neon in Antigravity"),
            ("Gemini four neon", "Gemini 4 Neon in Antigravity"),
            ("Gemini vier Neon", "Gemini 4 Neon in Antigravity"),
            ("GPT six point one Terra", "GPT-6.1 Terra in Codex"),
            ("ask for Neon", "ask for Gemini 4 Neon in Antigravity"),
            (
                "Neon in the evening",
                "Gemini 4 Neon in Antigravity in the evening",
            ),
        ];
        let mut mismatches = Vec::new();
        for (said, expected) in cases {
            let actual = format_final(
                said.to_owned(),
                &rules,
                true,
                spoken::Options::default(),
                None,
                &[],
                None,
                &no_apps(),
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

    /// Per-app scope: an app entry applies only in its app, and beats a global entry.
    #[test]
    fn an_app_entry_applies_only_in_its_app_and_beats_the_global_one() {
        let apps = apps_with(&["t3code", "other"]);
        let t3 = Some(WindowApp::new("t3code", "title"));
        let other = Some(WindowApp::new("other", "title"));
        let rules: Replacements = serde_json::from_value(json!([
            {"heard": "neon", "written": "Global Neon"},
            {"heard": "neon", "written": "T3 Neon", "app": "t3code"},
            {"heard": "use neon", "written": "Global Long"},
            {"heard": "neon", "written": "Other Neon", "app": "other"},
        ]))
        .unwrap();
        let cases = [
            // A longer global phrase beats a shorter app one.
            ("use neon", t3.as_ref(), "Global Long"),
            ("use neon", other.as_ref(), "Global Long"),
            ("use neon", None, "Global Long"),
            // For the same heard, the app's entry beats the global one.
            ("say neon", t3.as_ref(), "say T3 Neon"),
            ("say neon", other.as_ref(), "say Other Neon"),
            // With no bound window, only entries without an app apply.
            ("say neon", None, "say Global Neon"),
        ];
        let mut mismatches = Vec::new();
        for (said, window, expected) in cases {
            let actual = format_final(
                said.to_owned(),
                &rules,
                false,
                spoken::Options::default(),
                None,
                &[],
                window,
                &apps,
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

    /// The same heard in two different apps is accepted; a duplicate within one app is refused.
    #[test]
    fn heard_is_unique_within_one_app_scope() {
        // Same heard in two apps: accepted.
        assert!(
            serde_json::from_value::<Replacements>(json!([
                {"heard": "neon", "written": "A", "app": "one"},
                {"heard": "neon", "written": "B", "app": "two"},
            ]))
            .is_ok()
        );
        // Same heard globally and in one app: accepted.
        assert!(
            serde_json::from_value::<Replacements>(json!([
                {"heard": "neon", "written": "A"},
                {"heard": "neon", "written": "B", "app": "one"},
            ]))
            .is_ok()
        );
        // Duplicate within one app: refused.
        assert!(
            serde_json::from_value::<Replacements>(json!([
                {"heard": "neon", "written": "A", "app": "one"},
                {"heard": "Neon", "written": "B", "app": "one"},
            ]))
            .is_err()
        );
        // Duplicate globally: refused.
        assert!(
            serde_json::from_value::<Replacements>(json!([
                {"heard": "neon", "written": "A"},
                {"heard": "Neon", "written": "B"},
            ]))
            .is_err()
        );
    }

    /// An entry without `app` round-trips unchanged; one with `app` keeps it.
    #[test]
    fn the_app_field_round_trips() {
        let entries = json!([
            {"heard": "get hub", "written": "GitHub"},
            {"heard": "neon", "written": "Gemini 4 Neon", "app": "t3code"},
        ]);
        let rules: Replacements = serde_json::from_value(entries.clone()).unwrap();
        assert_eq!(serde_json::to_value(&rules).unwrap(), entries);
    }
}
