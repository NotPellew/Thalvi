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

/// Number words recognised when comparing a written name with what was said.
/// Maps the lower-case word to its digits, so comparison is exact string equality.
const NUMBER_WORDS: &[(&str, &str)] = &[
    ("zero", "0"),
    ("one", "1"),
    ("two", "2"),
    ("three", "3"),
    ("four", "4"),
    ("five", "5"),
    ("six", "6"),
    ("seven", "7"),
    ("eight", "8"),
    ("nine", "9"),
    ("ten", "10"),
    ("eleven", "11"),
    ("twelve", "12"),
    ("thirteen", "13"),
    ("fourteen", "14"),
    ("fifteen", "15"),
    ("sixteen", "16"),
    ("seventeen", "17"),
    ("eighteen", "18"),
    ("nineteen", "19"),
    ("twenty", "20"),
    ("thirty", "30"),
    ("forty", "40"),
    ("fifty", "50"),
    ("sixty", "60"),
    ("seventy", "70"),
    ("eighty", "80"),
    ("ninety", "90"),
    ("null", "0"),
    ("eins", "1"),
    ("ein", "1"),
    ("zwei", "2"),
    ("drei", "3"),
    ("vier", "4"),
    ("fünf", "5"),
    ("sechs", "6"),
    ("sieben", "7"),
    ("acht", "8"),
    ("neun", "9"),
    ("zehn", "10"),
    ("elf", "11"),
    ("zwölf", "12"),
    ("dreizehn", "13"),
    ("vierzehn", "14"),
    ("fünfzehn", "15"),
    ("sechzehn", "16"),
    ("siebzehn", "17"),
    ("achtzehn", "18"),
    ("neunzehn", "19"),
    ("zwanzig", "20"),
    ("dreißig", "30"),
    ("vierzig", "40"),
    ("fünfzig", "50"),
    ("sechzig", "60"),
    ("siebzig", "70"),
    ("achtzig", "80"),
    ("neunzig", "90"),
];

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

/// The window bound at wake and the configured apps, for choosing which replacements apply.
pub(crate) struct AppContext<'a> {
    pub window: Option<&'a WindowApp>,
    pub apps: &'a BTreeMap<String, App>,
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
    /// A rule applies when it has no `app`, or when its app owns the bound window. With no bound
    /// window, only rules without an app apply. For the same `heard`, an app's rule beats the
    /// global one.
    fn apply(&self, source: String, context: &AppContext) -> (String, Vec<Range<usize>>) {
        if self.is_empty() {
            return (source, Vec::new());
        }

        let applicable: Vec<&Replacement> = self
            .0
            .iter()
            .filter(|rule| match &rule.app {
                None => true,
                Some(name) => context.window.is_some_and(|window| {
                    context.apps.get(name).is_some_and(|app| app.owns(window))
                }),
            })
            .collect();
        if applicable.is_empty() {
            return (source, Vec::new());
        }

        // For the same folded heard, an applicable app rule replaces the global one, so the
        // global rule cannot win by expanding further after matching.
        let mut by_heard: BTreeMap<&str, &Replacement> = BTreeMap::new();
        for rule in &applicable {
            by_heard
                .entry(&rule.folded)
                .and_modify(|known| {
                    if rule.app.is_some() && known.app.is_none() {
                        *known = rule;
                    }
                })
                .or_insert(rule);
        }
        let applicable: Vec<&Replacement> = by_heard.into_values().collect();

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

        // Longest heard wins, then the earliest.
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

/// Whether two words are equal ignoring case, using the same fold as matching.
fn words_equal(a: &str, b: &str) -> bool {
    a.chars().map(fold_case).eq(b.chars().map(fold_case))
}

/// Splits text into words on spaces and hyphens, for comparing a written name with what was said.
fn words_of(text: &str) -> Vec<&str> {
    text.split([' ', '-'])
        .filter(|word| !word.is_empty())
        .collect()
}

/// The digits a word names, for comparing a written number with what was said.
/// Handles digits, English and German number words, and "for"=4, "to"/"too"=2.
/// Returns the canonical digit string so comparison is exact.
fn number_word_digits(word: &str) -> Option<String> {
    let lower = word.to_lowercase();
    // Already digits, possibly with a decimal point.
    if lower.chars().all(|c| c.is_ascii_digit() || c == '.')
        && lower.chars().any(|c| c.is_ascii_digit())
    {
        return Some(lower);
    }
    match lower.as_str() {
        "for" => return Some("4".to_string()),
        "to" | "too" => return Some("2".to_string()),
        _ => {}
    }
    NUMBER_WORDS
        .iter()
        .find_map(|(known, digits)| (lower == *known).then_some(digits.to_string()))
}

/// Which side of the match the source words are on, for reading a spoken decimal.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    /// Words before the match, closest first: the source is reversed, so a decimal reads
    /// fraction, "point", integer.
    Before,
    /// Words after the match, in order: a decimal reads integer, "point", fraction.
    After,
}

/// Tries to match the written word against the source words starting at `at`.
/// Returns the number of source words consumed, or `None` when they differ.
/// A written number also matches the same number said as words, with "point" or "Punkt"
/// for a decimal point, read in the order of `side`.
fn match_written_word(written: &str, source: &[&str], at: usize, side: Side) -> Option<usize> {
    let first = *source.get(at)?;
    if words_equal(written, first) {
        return Some(1);
    }
    let written_digits = number_word_digits(written)?;
    if let Some(source_digits) = number_word_digits(first)
        && written_digits == source_digits
    {
        return Some(1);
    }
    // A decimal: a number word, "point" or "Punkt", then another number word.
    let separator = source.get(at + 1)?.to_lowercase();
    if separator == "point" || separator == "punkt" {
        let a = number_word_digits(first)?;
        let b = number_word_digits(source.get(at + 2)?)?;
        let (integer, fraction) = match side {
            Side::Before => (b.as_str(), a.as_str()),
            Side::After => (a.as_str(), b.as_str()),
        };
        if written_digits == format!("{integer}.{fraction}") {
            return Some(3);
        }
    }
    None
}

/// Tries to match every written word against the source words, closest to the match first.
/// Returns the number of source words consumed, or `None` when any word differs.
fn match_context(written: &[&str], source: &[&str], side: Side) -> Option<usize> {
    let mut written_at = 0;
    let mut source_at = 0;
    while written_at < written.len() {
        let consumed = match_written_word(written[written_at], source, source_at, side)?;
        written_at += 1;
        source_at += consumed;
    }
    Some(source_at)
}

/// Whether the text between two byte offsets is only spaces or hyphens, so the words they
/// separate stand directly beside each other.
fn only_spaces_or_hyphens(text: &str) -> bool {
    text.chars().all(|c| c == ' ' || c == '-')
}

/// Expands each match to also consume the words of its own written name said directly beside it,
/// so a name said in full is written once. Each side is decided on its own; words that do not
/// match, or that are separated from the match by punctuation, stay as ordinary text.
fn expand_matches<'a>(matches: Vec<Match<'a>>, source: &str) -> Vec<Match<'a>> {
    // Word spans of the source, as (byte start, byte end, word).
    let words: Vec<(usize, usize, &str)> = source
        .split_word_bound_indices()
        .filter(|(_, segment)| segment.chars().any(char::is_alphanumeric))
        .map(|(start, segment)| (start, start + segment.len(), segment))
        .collect();

    matches
        .into_iter()
        .map(|found| {
            let written_words = words_of(&found.rule.written);
            let heard_words = words_of(&found.rule.heard);
            if written_words.len() <= heard_words.len() {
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

            // The source words directly before and after the match, closest first, but only
            // while spaces or hyphens alone separate them from the match and from each other.
            let mut before: Vec<&str> = Vec::new();
            let mut before_start = found.start;
            for &(start, end, word) in words[..first_word].iter().rev() {
                if !only_spaces_or_hyphens(&source[end..before_start]) {
                    break;
                }
                before.push(word);
                before_start = start;
            }
            let mut after: Vec<&str> = Vec::new();
            let mut after_end = found.end;
            for &(start, end, word) in words.iter().skip(end_word + 1) {
                if !only_spaces_or_hyphens(&source[after_end..start]) {
                    break;
                }
                after.push(word);
                after_end = end;
            }

            // Find the occurrence of the heard words inside the written words that takes in
            // the most surrounding words said in the dictation.
            let mut best: Option<(usize, usize)> = None;
            for at in 0..=written_words.len() - heard_words.len() {
                if !written_words[at..at + heard_words.len()]
                    .iter()
                    .zip(&heard_words)
                    .all(|(written, heard)| words_equal(written, heard))
                {
                    continue;
                }
                let written_before: Vec<&str> = written_words[..at].iter().rev().copied().collect();
                let written_after = &written_words[at + heard_words.len()..];

                let before_taken =
                    match_context(&written_before, &before, Side::Before).unwrap_or(0);
                let after_taken = match_context(written_after, &after, Side::After).unwrap_or(0);
                let taken = before_taken + after_taken;
                if best.is_none_or(|(best_before, best_after)| taken > best_before + best_after) {
                    best = Some((before_taken, after_taken));
                }
            }

            let Some((before_taken, after_taken)) = best else {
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
    context: &AppContext,
) -> numbers::Formatted {
    let numbers = numbers::Grammar::new(language, words, text.is_ascii());
    let (text, protected) = rules.apply(text, context);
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

    fn context<'a>(
        window: Option<&'a WindowApp>,
        apps: &'a BTreeMap<String, App>,
    ) -> AppContext<'a> {
        AppContext { window, apps }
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
        let apps = no_apps();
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
                    &context(None, &apps),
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
        let apps = no_apps();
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
                &context(None, &apps),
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
            {"heard": "code", "written": "Visual Studio Code"},
            {"heard": "Xbox", "written": "Gemini 13 Xbox"},
        ]))
        .unwrap();
        let apps = no_apps();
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
            // Punctuation between the name's words and the match stops the expansion.
            (
                "We tried Neon. In Antigravity it works",
                "We tried Gemini 4 Neon in Antigravity. In Antigravity it works",
            ),
            (
                "open Visual Studio. Code is next",
                "open Visual Studio. Visual Studio Code is next",
            ),
            // A decimal said in the wrong order does not match; number formatting still applies.
            ("GPT one point six Terra", "GPT 1.6 GPT-6.1 Terra in Codex"),
            // A German teen matching the written number is consumed.
            ("Gemini dreizehn Xbox", "Gemini 13 Xbox"),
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
                &context(None, &apps),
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
            // The app entry wins even when the global one would expand further; the app
            // entry's own written name has no "Gemini 4" before it, so those words stay.
            ("use Gemini 4 neon", t3.as_ref(), "use Gemini 4 T3 Neon"),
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
                &context(window, &apps),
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

    /// An app matched by its Windows executable, not only by its Linux class.
    #[test]
    fn an_app_entry_matches_by_windows_executable() {
        let mut apps = BTreeMap::new();
        apps.insert(
            "t3code".to_string(),
            App {
                classes: vec![],
                executables: vec!["T3 Code.exe".to_string()],
                shortcut: None,
                references: None,
            },
        );
        let rules: Replacements = serde_json::from_value(json!([
            {"heard": "neon", "written": "Global Neon"},
            {"heard": "neon", "written": "T3 Neon", "app": "t3code"},
        ]))
        .unwrap();
        // The executable name matches, ignoring case.
        let window = Some(WindowApp::new("t3 code.exe", "title"));
        let actual = format_final(
            "say neon".to_owned(),
            &rules,
            false,
            spoken::Options::default(),
            None,
            &[],
            &context(window.as_ref(), &apps),
        )
        .text;
        assert_eq!(actual, "say T3 Neon");
        // A different executable does not match.
        let other = Some(WindowApp::new("other.exe", "title"));
        let actual = format_final(
            "say neon".to_owned(),
            &rules,
            false,
            spoken::Options::default(),
            None,
            &[],
            &context(other.as_ref(), &apps),
        )
        .text;
        assert_eq!(actual, "say Global Neon");
    }

    /// Words are compared ignoring case with the same Unicode fold as matching.
    #[test]
    fn a_non_ascii_name_said_in_full_is_written_once() {
        let rules: Replacements = serde_json::from_value(json!([
            {"heard": "post", "written": "Österreich Post"},
        ]))
        .unwrap();
        let apps = no_apps();
        let actual = format_final(
            "österreich post".to_owned(),
            &rules,
            false,
            spoken::Options::default(),
            None,
            &[],
            &context(None, &apps),
        )
        .text;
        assert_eq!(actual, "Österreich Post");
    }
}
