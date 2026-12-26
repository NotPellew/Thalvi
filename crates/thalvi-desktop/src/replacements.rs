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

    /// Every app a replacement names must be configured; the error names the first unknown one.
    pub fn validate_apps(&self, apps: &BTreeMap<String, App>) -> Result<(), String> {
        for name in self.0.iter().filter_map(|rule| rule.app.as_deref()) {
            if !apps.contains_key(name) {
                return Err(format!(
                    "stt.replacements names the app {name:?}, which is not in apps."
                ));
            }
        }
        Ok(())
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
mod tests;
