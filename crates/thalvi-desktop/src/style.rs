//! Shapes delivered dictation in the chosen dictation style with fixed local rules.

use std::ops::Range;

use serde::{Deserialize, Serialize};

use crate::secondary::Language;

/// How delivered dictation is shaped before it is pasted or submitted.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Style {
    #[default]
    AsSaid,
    Polished,
    Casual,
    Notes,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tongue {
    English,
    German,
    Other,
}

impl Tongue {
    fn of(language: Option<Language>, text: &str) -> Self {
        match language.map(Language::code) {
            Some("en") => Self::English,
            Some("de") => Self::German,
            None if text.is_ascii() => Self::English,
            Some(_) | None => Self::Other,
        }
    }

    fn fillers(self) -> &'static [&'static str] {
        match self {
            Self::English => &["um", "umm", "uh", "uhh", "uhm", "erm", "hmm"],
            Self::German => &["äh", "ähm", "öh", "hm"],
            Self::Other => &[],
        }
    }
}

const ENGLISH_EXPANSIONS: [(&str, &str); 5] = [
    ("gonna", "going to"),
    ("wanna", "want to"),
    ("gotta", "got to"),
    ("kinda", "kind of"),
    ("lemme", "let me"),
];

const ENGLISH_CONNECTIVES: &[&[&str]] = &[
    &["and", "then"],
    &["okay", "so"],
    &["so"],
    &["yeah"],
    &["well"],
    &["and"],
];

const GERMAN_CONNECTIVES: &[&[&str]] = &[
    &["und", "dann"],
    &["na", "ja"],
    &["also"],
    &["ja"],
    &["und"],
];

/// `text` in `style`, using `language` to choose the rules.
#[must_use]
pub(crate) fn apply(text: &str, style: Style, language: Option<Language>) -> String {
    if style == Style::AsSaid {
        return text.to_owned();
    }
    let tongue = Tongue::of(language, text);
    let mut out = normalize(text);
    drop_fillers(&mut out, tongue);
    match style {
        Style::AsSaid => unreachable!("as said returns above"),
        Style::Polished => {
            if tongue == Tongue::English {
                expand_contractions(&mut out);
                english_i(&mut out, true);
            }
            if tongue != Tongue::Other {
                change_sentence_words(&mut out, true);
            }
            add_final_periods(&mut out);
        }
        Style::Casual => {
            if tongue == Tongue::English {
                english_i(&mut out, false);
            }
            if tongue != Tongue::Other {
                change_sentence_words(&mut out, false);
            }
            drop_short_final_period(&mut out);
        }
        Style::Notes => {
            if tongue != Tongue::Other {
                spoken_breaks(&mut out, tongue);
                note_items(&mut out, tongue);
            }
            drop_line_periods(&mut out);
        }
    }
    if out.chars().any(char::is_alphanumeric) {
        out
    } else {
        text.to_owned()
    }
}

fn normalize(text: &str) -> String {
    text.split('\n')
        .map(|line| {
            line.split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Which bytes belong to a URL or an email token: those stay exactly as said.
fn protected_mask(text: &str) -> Vec<bool> {
    let mut mask = vec![false; text.len() + 1];
    let mut start = None;
    for (at, character) in text.char_indices() {
        if character.is_whitespace() {
            if let Some(from) = start.take() {
                if is_link(&text[from..at]) {
                    mask[from..=at].fill(true);
                }
            }
        } else if start.is_none() {
            start = Some(at);
        }
    }
    if let Some(from) = start
        && is_link(&text[from..])
    {
        mask[from..].fill(true);
    }
    mask
}

fn is_link(chunk: &str) -> bool {
    chunk.contains("://") || chunk.contains('@') || chunk.to_ascii_lowercase().starts_with("www.")
}

/// Which bytes are inside a quoted span: contractions there are not expanded or changed.
fn quote_mask(text: &str) -> Vec<bool> {
    let mut mask = vec![false; text.len() + 1];
    let mut expected: Vec<char> = Vec::new();
    for (at, character) in text.char_indices() {
        mask[at] = !expected.is_empty();
        match character {
            '"' => toggle(&mut expected, '"', '"'),
            '“' => {
                if expected.last() == Some(&'“') {
                    expected.pop();
                } else {
                    expected.push('”');
                }
            }
            '„' => expected.push('“'),
            '«' => expected.push('»'),
            '»' => {
                if expected.last() == Some(&'«') {
                    expected.pop();
                }
            }
            '”' => {
                if expected.last() == Some(&'“') {
                    expected.pop();
                }
            }
            _ => {}
        }
    }
    mask
}

fn toggle(expected: &mut Vec<char>, open: char, close: char) {
    if expected.last() == Some(&open) {
        expected.pop();
    } else {
        expected.push(close);
    }
}

struct Word {
    text: String,
    lower: String,
    start: usize,
    end: usize,
    protected: bool,
    quoted: bool,
}

/// Runs of letters and digits, keeping an apostrophe inside a contraction with the word.
fn words(text: &str, protected: &[bool], quoted: &[bool]) -> Vec<Word> {
    let mut result = Vec::new();
    let mut start = None;
    let mut end = 0;
    for (at, character) in text.char_indices() {
        if character.is_alphanumeric() {
            start.get_or_insert(at);
            end = at + character.len_utf8();
        } else if (character == '\'' || character == '’')
            && start.is_some()
            && text[end..].chars().next().is_some_and(char::is_alphabetic)
        {
            end = at + character.len_utf8();
        } else if let Some(from) = start.take() {
            result.push(Word {
                text: text[from..end].to_owned(),
                lower: text[from..end].to_lowercase(),
                start: from,
                end,
                protected: protected.get(from).copied().unwrap_or(false),
                quoted: quoted.get(from).copied().unwrap_or(false),
            });
            end = 0;
        }
    }
    if let Some(from) = start {
        result.push(Word {
            text: text[from..end].to_owned(),
            lower: text[from..end].to_lowercase(),
            start: from,
            end,
            protected: protected.get(from).copied().unwrap_or(false),
            quoted: quoted.get(from).copied().unwrap_or(false),
        });
    }
    result
}

fn no_marks(text: &str) -> Vec<bool> {
    vec![false; text.len() + 1]
}

fn apply_edits(text: &mut String, mut edits: Vec<(Range<usize>, String)>) {
    edits.sort_by_key(|(range, _)| range.start);
    for (range, replacement) in edits.into_iter().rev() {
        text.replace_range(range, &replacement);
    }
}

fn first_letter(text: &str, upper: bool) -> String {
    let mut letters = text.chars();
    let Some(first) = letters.next() else {
        return String::new();
    };
    let changed: String = if upper {
        first.to_uppercase().collect()
    } else {
        first.to_lowercase().collect()
    };
    format!("{changed}{}", letters.as_str())
}

/// Acronyms and words with an inner capital keep their case.
fn keep_case(word: &str) -> bool {
    let letters: Vec<char> = word.chars().filter(|character| character.is_alphabetic()).collect();
    letters.len() >= 2 && letters.iter().all(|letter| letter.is_uppercase())
        || letters.iter().skip(1).any(|letter| letter.is_uppercase())
}

fn line_ranges(text: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut start = 0;
    for (at, _) in text.match_indices('\n') {
        ranges.push(start..at);
        start = at + 1;
    }
    ranges.push(start..text.len());
    ranges
}

fn drop_fillers(text: &mut String, tongue: Tongue) {
    if tongue == Tongue::Other {
        return;
    }
    let protected = protected_mask(text);
    let mut edits = Vec::new();
    for word in words(text, &protected, &no_marks(text)) {
        if word.protected || !tongue.fillers().contains(&word.lower.as_str()) {
            continue;
        }
        let mut start = word.start;
        let mut end = word.end;
        let before = text[..start].trim_end();
        if before.ends_with(',') {
            start = before.len() - 1;
        }
        let after = text[end..].trim_start();
        if after.starts_with(',') {
            end += text[end..].len() - after.len() + 1;
        }
        edits.push((start..end, String::new()));
    }
    apply_edits(text, edits);
    *text = normalize(text);
}

fn expand_contractions(text: &mut String) {
    let protected = protected_mask(text);
    let quoted = quote_mask(text);
    let mut edits = Vec::new();
    for word in words(text, &protected, &quoted) {
        if word.protected || word.quoted {
            continue;
        }
        let Some((_, expanded)) = ENGLISH_EXPANSIONS
            .iter()
            .find(|(spoken, _)| *spoken == word.lower)
        else {
            continue;
        };
        let replacement = if word
            .text
            .chars()
            .next()
            .is_some_and(char::is_uppercase)
        {
            first_letter(expanded, true)
        } else {
            (*expanded).to_owned()
        };
        edits.push((word.start..word.end, replacement));
    }
    apply_edits(text, edits);
}

fn english_i(text: &mut String, upper: bool) {
    let protected = protected_mask(text);
    let quoted = quote_mask(text);
    let mut edits = Vec::new();
    for word in words(text, &protected, &quoted) {
        if word.protected || word.quoted {
            continue;
        }
        let replacement = match word.lower.as_str() {
            "i" => "i",
            "i'm" => "i'm",
            "i've" => "i've",
            "i'll" => "i'll",
            "i'd" => "i'd",
            _ => continue,
        };
        let replacement = if upper {
            first_letter(replacement, true)
        } else {
            replacement.to_owned()
        };
        if replacement != word.text {
            edits.push((word.start..word.end, replacement));
        }
    }
    apply_edits(text, edits);
}

/// Capitalizes or lowercases the first letter of each line and after a sentence mark.
fn change_sentence_words(text: &mut String, upper: bool) {
    let protected = protected_mask(text);
    let quoted = quote_mask(text);
    let mut edits = Vec::new();
    for line in line_ranges(text) {
        let line_text = &text[line.clone()];
        let mut previous = line.start;
        let mut first = true;
        for word in words(line_text, &protected[line.start..], &quoted[line.start..]) {
            let start = line.start + word.start;
            let begins = first || {
                let gap = &text[previous..start];
                let trimmed = gap.trim_end();
                trimmed.chars().next_back().is_some_and(|mark| {
                    let at = previous + trimmed.len() - mark.len_utf8();
                    matches!(mark, '.' | '!' | '?')
                        && !protected.get(at).copied().unwrap_or(false)
                })
            };
            if begins
                && !word.protected
                && !keep_case(&word.text)
                && word
                    .text
                    .chars()
                    .next()
                    .is_some_and(char::is_alphabetic)
            {
                let mut letters = word.text.chars();
                let first = letters.next().unwrap_or(' ');
                let changed: String = if upper {
                    first.to_uppercase().collect()
                } else {
                    first.to_lowercase().collect()
                };
                edits.push((start..start + first.len_utf8(), changed));
            }
            previous = line.start + word.end;
            first = false;
        }
    }
    apply_edits(text, edits);
}

fn add_final_periods(text: &mut String) {
    let mut edits = Vec::new();
    for line in line_ranges(text) {
        let trimmed = text[line.clone()].trim_end();
        if trimmed.is_empty() {
            continue;
        }
        let end = line.start + trimmed.len();
        let mut before_quotes = trimmed;
        let mut last = before_quotes.chars().next_back().unwrap_or(' ');
        while matches!(last, '"' | '”' | '“' | '»') {
            before_quotes = &before_quotes[..before_quotes.len() - last.len_utf8()];
            last = before_quotes.chars().next_back().unwrap_or(' ');
        }
        if !matches!(last, '.' | '!' | '?' | '…' | ':' | ';') {
            edits.push((end..end, ".".to_owned()));
        }
    }
    apply_edits(text, edits);
}

fn drop_short_final_period(text: &mut String) {
    if text.contains('\n') {
        return;
    }
    let protected = protected_mask(text);
    let mut ends = Vec::new();
    for (at, character) in text.char_indices() {
        if protected.get(at).copied().unwrap_or(false) {
            continue;
        }
        match character {
            '!' | '?' | '…' => ends.push(at),
            '.' => {
                let next = text[at + character.len_utf8()..].chars().next();
                if next.is_none_or(char::is_whitespace) {
                    ends.push(at);
                }
            }
            _ => {}
        }
    }
    if ends.len() == 1 && ends[0] + 1 == text.len() && text.ends_with('.') {
        text.pop();
    }
}

const NOTE_PHRASES: &[(&[&str], &str)] = &[
    (&["new", "line"], "\n"),
    (&["neue", "zeile"], "\n"),
    (&["bullet", "point"], "\n- "),
    (&["bullet"], "\n- "),
    (&["stichpunkt"], "\n- "),
];

fn spoken_breaks(text: &mut String, tongue: Tongue) {
    if tongue == Tongue::Other {
        return;
    }
    let protected = protected_mask(text);
    let quoted = quote_mask(text);
    let words = words(text, &protected, &quoted);
    let phrases = NOTE_PHRASES;
    let mut edits = Vec::new();
    let mut at = 0;
    while at < words.len() {
        let phrase = phrases.iter().find_map(|(spoken, rendered)| {
            (spoken.len() + at <= words.len()
                && spoken
                    .iter()
                    .zip(&words[at..])
                    .all(|(word, said)| *word == said.lower)
                && !words[at..at + spoken.len()]
                    .iter()
                    .any(|word| word.protected || word.quoted))
            .then_some((spoken.len(), *rendered))
        });
        if let Some((used, rendered)) = phrase {
            let last = at + used;
            edits.push((words[at].start..words[last - 1].end, rendered.to_owned()));
            at = last;
        } else {
            at += 1;
        }
    }
    apply_edits(text, edits);
    *text = normalize(text).trim_matches('\n').to_owned();
}

fn note_items(text: &mut String, tongue: Tongue) {
    let protected = protected_mask(text);
    let mut lines = Vec::new();
    for line in line_ranges(text) {
        let parts = split_sentences(&text[line.clone()], &protected[line.start..]);
        if parts.len() > 1 {
            lines.extend(parts.into_iter().map(|part| format!("- {}", part.trim_start_matches("- "))));
        } else {
            lines.push(text[line].to_owned());
        }
    }
    let mut shaped = Vec::new();
    for line in lines {
        let mut owned = line;
        drop_connectives(&mut owned, tongue);
        capitalize_line(&mut owned);
        shaped.push(owned);
    }
    *text = shaped.join("\n");
}

fn split_sentences(line: &str, protected: &[bool]) -> Vec<String> {
    let mut parts = Vec::new();
    let mut start = 0;
    for (at, character) in line.char_indices() {
        if protected.get(at).copied().unwrap_or(false)
            || !matches!(character, '.' | '!' | '?' | '…')
        {
            continue;
        }
        let after = &line[at + character.len_utf8()..];
        let trimmed = after.trim_start();
        if trimmed.len() < after.len()
            && trimmed.chars().next().is_some_and(char::is_alphanumeric)
        {
            let end = at + character.len_utf8() + (after.len() - trimmed.len());
            parts.push(line[start..end].trim().to_owned());
            start = end;
        }
    }
    parts.push(line[start..].trim().to_owned());
    parts
}

fn drop_connectives(line: &mut String, tongue: Tongue) {
    let phrases = match tongue {
        Tongue::English => ENGLISH_CONNECTIVES,
        Tongue::German => GERMAN_CONNECTIVES,
        Tongue::Other => return,
    };
    loop {
        let protected = protected_mask(line);
        let words = words(line, &protected, &no_marks(line));
        let Some(first) = words.first() else {
            break;
        };
        if first.protected {
            break;
        }
        let Some(phrase) = phrases.iter().find(|phrase| {
            phrase.len() <= words.len()
                && phrase.iter().zip(&words).all(|(word, said)| *word == said.lower)
        }) else {
            break;
        };
        let mut end = words[phrase.len() - 1].end;
        let after = line[end..].trim_start();
        if after.starts_with(',') {
            end += line[end..].len() - after.len() + 1;
        }
        line.replace_range(first.start..end, "");
        *line = normalize(line);
    }
}

fn capitalize_line(line: &mut String) {
    let protected = protected_mask(line);
    let words = words(line, &protected, &no_marks(line));
    let Some(word) = words.first() else {
        return;
    };
    if word.protected || keep_case(&word.text) {
        return;
    }
    let mut letters = word.text.chars();
    let Some(first) = letters.next() else {
        return;
    };
    if !first.is_alphabetic() {
        return;
    }
    let changed: String = first.to_uppercase().collect();
    line.replace_range(word.start..word.start + first.len_utf8(), &changed);
}

fn drop_line_periods(text: &mut String) {
    let mut lines = Vec::new();
    for line in text.split('\n') {
        lines.push(line.strip_suffix('.').unwrap_or(line).to_owned());
    }
    *text = lines.join("\n");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn language(code: &str) -> Option<Language> {
        Language::parse(code).unwrap()
    }

    // (name, said, language, as said, polished, casual, notes)
    const CASES: &[(
        &str,
        &str,
        &str,
        &str,
        &str,
        &str,
        &str,
    )] = &[
        (
            "the issue example",
            "yeah so i'm gonna send it tomorrow",
            "en",
            "yeah so i'm gonna send it tomorrow",
            "Yeah so I'm going to send it tomorrow.",
            "yeah so i'm gonna send it tomorrow",
            "I'm gonna send it tomorrow",
        ),
        (
            "a german filler",
            "äh, ich bin heute müde",
            "de",
            "äh, ich bin heute müde",
            "Ich bin heute müde.",
            "ich bin heute müde",
            "Ich bin heute müde",
        ),
        (
            "quotes",
            "he said \"i'm gonna do it\" and left",
            "en",
            "he said \"i'm gonna do it\" and left",
            "He said \"i'm gonna do it\" and left.",
            "he said \"i'm gonna do it\" and left",
            "He said \"i'm gonna do it\" and left",
        ),
        (
            "acronyms",
            "ok, API and OK are fine",
            "en",
            "ok, API and OK are fine",
            "Ok, API and OK are fine.",
            "ok, API and OK are fine",
            "Ok, API and OK are fine",
        ),
        (
            "a url",
            "um, see https://example.com/a?b=1 for details",
            "en",
            "um, see https://example.com/a?b=1 for details",
            "See https://example.com/a?b=1 for details.",
            "see https://example.com/a?b=1 for details",
            "See https://example.com/a?b=1 for details",
        ),
        (
            "a single word",
            "hello",
            "en",
            "hello",
            "Hello.",
            "hello",
            "Hello",
        ),
        (
            "a line break",
            "first line\nsecond line",
            "en",
            "first line\nsecond line",
            "First line.\nSecond line.",
            "first line\nsecond line",
            "First line\nSecond line",
        ),
        (
            "spoken lines",
            "one new line two",
            "en",
            "one new line two",
            "One new line two.",
            "one new line two",
            "One\nTwo",
        ),
        (
            "only fillers",
            "um, uh hmm",
            "en",
            "um, uh hmm",
            "um, uh hmm",
            "um, uh hmm",
            "um, uh hmm",
        ),
        (
            "another language",
            "bonjour, je suis là",
            "fr",
            "bonjour, je suis là",
            "bonjour, je suis là.",
            "bonjour, je suis là",
            "bonjour, je suis là",
        ),
        (
            "two sentences",
            "erste Sache. Zweite Sache.",
            "de",
            "erste Sache. Zweite Sache.",
            "Erste Sache. Zweite Sache.",
            "erste Sache. zweite Sache.",
            "- Erste Sache\n- Zweite Sache",
        ),
        (
            "german bullet points",
            "punkt bullet eins bullet point zwei",
            "de",
            "punkt bullet eins bullet point zwei",
            "Punkt bullet eins bullet point zwei.",
            "punkt bullet eins bullet point zwei",
            "Punkt\n- Eins\n- Zwei",
        ),
        (
            "connectives",
            "Yeah, so, I think it works",
            "en",
            "Yeah, so, I think it works",
            "Yeah, so, I think it works.",
            "yeah, so, i think it works",
            "I think it works",
        ),
        (
            "adjacent fillers and line breaks",
            "um, uh, hello:\n uh, world",
            "en",
            "um, uh, hello:\n uh, world",
            "Hello:\nWorld.",
            "hello:\nworld",
            "Hello:\nWorld",
        ),
        (
            "ellipses stay intact",
            "Please wait...",
            "en",
            "Please wait...",
            "Please wait...",
            "please wait...",
            "Please wait...",
        ),
        (
            "an expansion after a closed quote",
            "he said „gonna“ then «kinda» and i wanna go",
            "en",
            "he said „gonna“ then «kinda» and i wanna go",
            "He said „gonna“ then «kinda» and I want to go.",
            "he said „gonna“ then «kinda» and i wanna go",
            "He said „gonna“ then «kinda» and i wanna go",
        ),
        (
            "a final link keeps its punctuation",
            "write to Gonna@Example.test.",
            "en",
            "write to Gonna@Example.test.",
            "Write to Gonna@Example.test.",
            "write to Gonna@Example.test.",
            "Write to Gonna@Example.test.",
        ),
        (
            "spoken phrases stay within a line",
            "first new\nline second",
            "en",
            "first new\nline second",
            "First new.\nLine second.",
            "first new\nline second",
            "First new\nLine second",
        ),
    ];

    #[test]
    fn each_style_shapes_the_same_dictation_with_local_rules() {
        for (name, said, code, as_said, polished, casual, notes) in CASES {
            let language = language(code);
            assert_eq!(apply(said, Style::AsSaid, language), *as_said, "{name}");
            assert_eq!(apply(said, Style::Polished, language), *polished, "{name}");
            assert_eq!(apply(said, Style::Casual, language), *casual, "{name}");
            assert_eq!(apply(said, Style::Notes, language), *notes, "{name}");
        }
    }
}
