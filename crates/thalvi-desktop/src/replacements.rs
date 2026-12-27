//! Validates configured phrase replacements and formats final dictation text.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use regex_syntax::hir::{ClassUnicode, ClassUnicodeRange};
use serde::{Deserialize, Serialize};
use unicode_segmentation::UnicodeSegmentation;

use crate::host::{App, WindowApp};
use crate::{numbers, secondary::Language, spoken};

pub(crate) const MAX_REPLACEMENTS: usize = 1000;
const MAX_REPLACEMENT_CHARS: usize = 60;
/// The marks of a written name that may be missing in the dictation. Symbols such as "+" may not.
const SENTENCE_MARKS: [char; 8] = ['.', '!', '?', ',', ':', ';', '\'', '’'];

/// Validated whole-word corrections to final dictation text.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Vec<FileReplacement>")]
pub struct Replacements(Vec<Replacement>);

/// One validated correction.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Replacement {
    pub(crate) heard: String,
    pub(crate) written: String,
    /// The key of an `apps` entry this replacement is limited to; `None` means every app.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) app: Option<String>,
    /// `heard` as it is matched, the same for every spelling that differs only in case.
    #[serde(skip)]
    pub(crate) folded: String,
    #[serde(skip)]
    length: usize,
}

struct Match<'a> {
    span: Range<usize>,
    rule: &'a Replacement,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FileReplacement {
    pub(crate) heard: String,
    pub(crate) written: String,
    #[serde(default)]
    pub(crate) app: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum ReplacementError {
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

    /// The first `rules` up to the limit; no two may be for the same phrase and app.
    pub(crate) fn first(rules: impl Iterator<Item = Replacement>) -> Self {
        Self(rules.take(MAX_REPLACEMENTS).collect())
    }

    pub(crate) fn rules(&self) -> &[Replacement] {
        &self.0
    }

    /// Every app a replacement names must be configured; the error names the first unknown one.
    pub fn validate_apps(&self, apps: &BTreeMap<String, App>) -> Result<(), String> {
        for name in self.0.iter().filter_map(|rule| rule.app.as_deref()) {
            if !apps.keys().any(|known| same_app(known, name)) {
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

        let applicable = self.0.iter().filter(|rule| match &rule.app {
            None => true,
            Some(name) => context.window.is_some_and(|window| {
                context
                    .apps
                    .iter()
                    .any(|(known, app)| same_app(known, name) && app.owns(window))
            }),
        });
        let mut by_heard: BTreeMap<&str, &Replacement> = BTreeMap::new();
        for rule in applicable {
            by_heard
                .entry(&rule.folded)
                .and_modify(|known| {
                    if rule.app.is_some() {
                        *known = rule;
                    }
                })
                .or_insert(rule);
        }

        let folded = Folded::new(&source);
        let mut matches: Vec<Match<'_>> = by_heard
            .into_values()
            .flat_map(|rule| {
                folded
                    .find(&rule.folded)
                    .map(move |span| Match { span, rule })
            })
            .collect();
        if matches.is_empty() {
            return (source, Vec::new());
        }

        matches.sort_unstable_by_key(Match::priority);
        let mut selected: BTreeMap<usize, Match<'_>> = BTreeMap::new();
        for found in matches {
            if selected
                .range(..found.span.end)
                .next_back()
                .is_none_or(|(_, previous)| previous.span.end <= found.span.start)
            {
                selected.insert(found.span.start, found);
            }
        }
        let selected = take_in_full_names(selected.into_values().collect(), &source);

        let mut text = String::with_capacity(source.len());
        let mut protected = Vec::with_capacity(selected.len());
        let mut copied = 0;
        for found in selected {
            text.push_str(&source[copied..found.span.start]);
            let start = text.len();
            text.push_str(&found.rule.written);
            protected.push(start..text.len());
            copied = found.span.end;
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
        let rules = entries
            .into_iter()
            .map(Replacement::try_from)
            .collect::<Result<Vec<_>, _>>()?;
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

impl TryFrom<FileReplacement> for Replacement {
    type Error = ReplacementError;

    fn try_from(
        FileReplacement {
            heard,
            written,
            app,
        }: FileReplacement,
    ) -> Result<Self, Self::Error> {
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
        Ok(Self {
            heard,
            written,
            app,
            folded,
            length,
        })
    }
}

/// Whether two keys of `apps` name the same app: computers may spell it in different case.
pub(crate) fn same_app(one: &str, other: &str) -> bool {
    one.to_lowercase() == other.to_lowercase()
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

/// Text folded for matching whole words ignoring case.
struct Folded {
    text: String,
    /// Where each word boundary is in the folded text and in the source.
    boundaries: Vec<(usize, usize)>,
}

impl Folded {
    fn new(source: &str) -> Self {
        let mut text = String::with_capacity(source.len());
        let mut boundaries: Vec<_> = source
            .split_word_bound_indices()
            .map(|(start, segment)| {
                let offset = text.len();
                text.extend(segment.chars().map(fold_case));
                (offset, start)
            })
            .collect();
        boundaries.push((text.len(), source.len()));
        Self { text, boundaries }
    }

    /// The source spans that are `heard`, which is already folded, as whole words.
    fn find(&self, heard: &str) -> impl Iterator<Item = Range<usize>> {
        self.boundaries.iter().filter_map(move |&(offset, start)| {
            if !self.text[offset..].starts_with(heard) {
                return None;
            }
            let end = self
                .boundaries
                .binary_search_by_key(&(offset + heard.len()), |&(offset, _)| offset)
                .ok()?;
            Some(start..self.boundaries[end].1)
        })
    }
}

impl Match<'_> {
    /// The longest heard phrase wins, then the earliest.
    fn priority(&self) -> (Reverse<usize>, usize) {
        (Reverse(self.rule.length), self.span.start)
    }
}

/// Widens each match over the words of its written name said beside it. A name said in full also
/// takes in the matches inside it; one that would cut another match in two stays narrow.
fn take_in_full_names<'a>(selected: Vec<Match<'a>>, source: &str) -> Vec<Match<'a>> {
    let mut order: Vec<usize> = (0..selected.len()).collect();
    order.sort_unstable_by_key(|&at| selected[at].priority());
    let mut kept: Vec<Option<Match<'a>>> = selected.into_iter().map(Some).collect();
    for at in order {
        let Some(mut found) = kept[at].take() else {
            continue;
        };
        for side in name_beside(found.rule, source, &found.span) {
            let within =
                |other: &Match| side.start <= other.span.start && other.span.end <= side.end;
            let apart =
                |other: &Match| other.span.end <= side.start || side.end <= other.span.start;
            if kept
                .iter()
                .flatten()
                .all(|other| within(other) || apart(other))
            {
                for other in &mut kept {
                    other.take_if(|other| within(other));
                }
                found.span = found.span.start.min(side.start)..found.span.end.max(side.end);
            }
        }
        kept[at] = Some(found);
    }
    kept.into_iter().flatten().collect()
}

/// The source spans before and after a match that say the rest of its written name, from the
/// place of the heard phrase in that name which takes in the most words.
fn name_beside(rule: &Replacement, source: &str, span: &Range<usize>) -> Vec<Range<usize>> {
    // A name may be written with hyphens where it was heard with spaces.
    Folded::new(&rule.written.replace('-', " "))
        .find(&rule.folded.replace('-', " "))
        .map(|heard| {
            let before = said_beside(&rule.written[..heard.start], &source[..span.start], true)
                .map(|(words, start)| (words, start..span.start));
            let after = said_beside(&rule.written[heard.end..], &source[span.end..], false)
                .map(|(words, end)| (words, span.end..span.end + end));
            before.into_iter().chain(after).collect::<Vec<_>>()
        })
        .max_by_key(|sides| sides.iter().map(|(words, _)| words).sum::<usize>())
        .unwrap_or_default()
        .into_iter()
        .map(|(_, side)| side)
        .collect()
}

/// How many words `written` has, and where they reach in `said`, when `said` ends (`at_end`) or
/// starts with all of them.
fn said_beside(written: &str, said: &str, at_end: bool) -> Option<(usize, usize)> {
    // Every character of a name takes at most two words to say, each with a space.
    let reach = 4 * written.len();
    let mut segments: Vec<_> = if at_end {
        said.split_word_bound_indices().rev().take(reach).collect()
    } else {
        said.split_word_bound_indices().take(reach).collect()
    };
    if at_end {
        segments.reverse();
    }
    let name: Vec<_> = written.split_word_bound_indices().collect();
    [false, true].into_iter().find_map(|homophones| {
        let mut name = spoken_words(&name, homophones);
        let mut said = spoken_words(&segments, homophones);
        if at_end {
            name.reverse();
            said.reverse();
        }
        let mut said = said.into_iter().peekable();
        let mut edge = None;
        for (written, _) in &name {
            // Nobody says the "!" of "Yahoo! Mail" or the "'" of "McDonald's".
            let is_number = written.starts_with(|character: char| character.is_ascii_digit());
            let unmarked = if is_number {
                written.clone()
            } else {
                written.replace(SENTENCE_MARKS, "")
            };
            if unmarked.is_empty() && said.peek().is_none_or(|(word, _)| word != written) {
                continue;
            }
            let (mut word, mut span) = said.next()?;
            // A year or a code is said as several numbers: "twenty twenty two", "three six five".
            // A name with a mark inside may be heard as several words: "node js".
            let joins =
                written.bytes().all(|byte| byte.is_ascii_digit()) || unmarked.len() < written.len();
            while word != *written && word != unmarked {
                if word.len() >= written.len() || !joins {
                    return None;
                }
                let next;
                (next, span) = said.next()?;
                word = if at_end { next + &word } else { word + &next };
            }
            edge = Some(if at_end { span.start } else { span.end });
        }
        Some((name.len(), edge?))
    })
}

/// The words and symbols of `segments` folded, with every number as digits, and their spans. With
/// `homophones`, "for" is the number four and "to" and "too" are two.
fn spoken_words(segments: &[(usize, &str)], homophones: bool) -> Vec<(String, Range<usize>)> {
    let segments: Vec<_> = segments
        .iter()
        .filter(|(_, segment)| {
            !segment
                .chars()
                .all(|character| matches!(character, ' ' | '-'))
        })
        .collect();
    let lower: Vec<String> = segments
        .iter()
        .map(|(_, segment)| match segment.to_lowercase().as_str() {
            "for" if homophones => "four".to_owned(),
            "to" | "too" if homophones => "two".to_owned(),
            word => word.to_owned(),
        })
        .collect();
    let lower: Vec<&str> = lower.iter().map(String::as_str).collect();
    let mut words = Vec::new();
    let mut at = 0;
    while let Some((start, segment)) = segments.get(at) {
        let (word, used) = numbers::spoken_number(&lower[at..])
            .unwrap_or_else(|| (segment.chars().map(fold_case).collect(), 1));
        let (last, end) = segments[at + used - 1];
        words.push((word, *start..last + end.len()));
        at += used;
    }
    words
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
